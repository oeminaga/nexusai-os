//! Interactive text editor core backing the `edit` / `nano` console commands.
//!
//! This module is deliberately PURE: no drivers, no UART, no timer, no fs.
//! All terminal I/O lives in `cli.rs` (`handle_edit_command`); everything here
//! is byte-slice logic over an in-memory line model so it can be exercised by
//! the host-native unit tests (`tests/kernel_unit_tests.rs`) exactly as the
//! kernel runs it. The only dependency is the sibling pure leaf
//! `unicode_width` (reached as `super::unicode_width`, which the host crate
//! aliases at its root).
//!
//! Invariants the rest of the console relies on:
//!
//!   * `lines` is NEVER empty -- an "empty" buffer is one empty line. Cursor
//!     and cut/join logic all assume `lines.len() >= 1`.
//!   * Lines never contain `\n`; a trailing `\r` is stripped on load so CRLF
//!     files edit cleanly and save back as LF (the kernel FS is the source of
//!     truth for on-device files; nothing else here writes CRLF).
//!   * `cursor_x` is a BYTE offset into the line and, after any cursor motion
//!     or edit made through this API, sits on a UTF-8 char boundary (typing
//!     a multi-byte char arrives one byte per key, so the cursor is briefly
//!     mid-sequence until its continuation bytes land -- harmless).
//!   * Content is capped at `EDITOR_MAX_BYTES` so any buffer the editor can
//!     hold has a bounded memory cost; inserts that would exceed the cap are
//!     refused (the UI keeps a stable frame rather than corrupting state).
//!     A file that did not fit on load sets `truncated` so the CLI can make
//!     the operator confirm before a save silently drops its tail.
//!
//! Usability overhaul (2026-11-03, operator report "nano is not user
//! friendly"): every mutation now funnels through one range-replace
//! primitive that records an undo entry (^Z / M-U undo, M-E redo, typing
//! runs coalesce into one step); UTF-8 aware cursor motion and deletion
//! (the old byte-wise Backspace split CJK/umlaut chars into invalid bytes);
//! display-column aware rendering (tabs expand, control bytes show as `^X`,
//! wide chars take two cells) with a sticky column for vertical moves;
//! nano-style accumulating cut buffer; search / replace / go-to-line; word
//! motion; auto-indent; soft tabs; and a bracketed-paste mode so pasted
//! code is not re-indented by auto-indent.

use alloc::vec::Vec;

use super::unicode_width as uw;

/// Hard cap on total buffer content in bytes (saved size, newlines included).
///
/// Originally mirrored the old 128 KiB `fs::MAX_FILE_BYTES`; EFS2 lifted the
/// FS limit, but the editor keeps the cap as a memory bound for a console
/// tool -- the undo log can hold a few copies of large cuts. Larger files
/// open truncated with `EditorBuffer::truncated` set.
pub const EDITOR_MAX_BYTES: usize = 128 * 1024;

/// Longest single line the editor will hold. Insertions past this are
/// refused; loaded lines are truncated (and flag `truncated`). Raised from
/// 512 (2026-11-03): minified JSON / long log lines were silently cut on
/// open and the cut tail was lost on the next save.
pub const EDITOR_MAX_LINE: usize = 4096;

/// Default lines moved per PageUp/PageDown (`EditorBuffer::page_rows`). This
/// is the text-row count of the 80x24 FALLBACK frame rendered by `cli.rs`
/// (21 text rows + status + two hint rows) when the terminal does not answer
/// the size query; a measured terminal overrides `page_rows`.
pub const EDITOR_PAGE_ROWS: usize = 21;

/// Tab stop used to RENDER a hard `\t` (what `cat` shows on an 80-col
/// terminal, so the editor and the pager agree on alignment).
pub const TAB_WIDTH: usize = 8;

/// Undo history depth; the oldest entry is dropped past this.
pub const UNDO_LIMIT: usize = 512;

/// One decoded keypress. Produced by [`decode_key`] from the raw byte stream;
/// consumed by [`EditorBuffer::move_cursor`] and the CLI edit loop.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Key {
    /// A printable byte (0x20..=0x7e, >= 0x80, or Tab). Carried raw -- the
    /// buffer stores bytes, not chars, so UTF-8 passes through untouched.
    Char(u8),
    Backspace,
    Delete,
    Enter,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Home,
    End,
    PageUp,
    PageDown,
    /// Ctrl+Left / Alt+Left (`CSI 1;5D` / `CSI 1;3D`).
    WordLeft,
    /// Ctrl+Right / Alt+Right.
    WordRight,
    /// Ctrl+Home.
    BufferStart,
    /// Ctrl+End.
    BufferEnd,
    /// Ctrl+<letter>; the byte is the LOWERCASE letter (`Ctrl(b'x')` = ^X).
    /// Note ^I (Tab), ^M/^J (Enter) and ^H (Backspace) are shadowed by their
    /// own keys, as on any real terminal. 0x1c..=0x1f decode as
    /// `Ctrl(b'\\')`, `Ctrl(b']')`, `Ctrl(b'^')`, `Ctrl(b'_')`.
    Ctrl(u8),
    /// Meta/Alt+<key>: ESC followed by a printable byte (nano's `M-x`). The
    /// byte is lowercased for letters.
    Alt(u8),
    /// Bracketed paste start / end (`CSI 200~` / `CSI 201~`), emitted by
    /// terminals after the editor enables mode 2004.
    PasteStart,
    PasteEnd,
    /// A bare ESC that no sequence followed. Never produced by the state
    /// machine itself (a lone ESC is buffered until the next byte); the CLI
    /// gets it from [`EscParser::flush`] after an input-idle timeout.
    Escape,
    /// A byte or escape sequence that means nothing to the editor.
    Unknown,
}

/// What kind of edit an undo entry records; consecutive entries of the same
/// typing/deleting kind coalesce into one undo step.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum EditKind {
    Typing,
    Backspace,
    DeleteForward,
    Other,
}

/// One reversible edit: at `(y, x)` the text `removed` was replaced by
/// `inserted` (either may be empty; both may span lines via `\n`).
struct UndoEntry {
    y: usize,
    x: usize,
    removed: Vec<u8>,
    inserted: Vec<u8>,
    /// Cursor `(x, y)` before / after the edit.
    before: (usize, usize),
    after: (usize, usize),
    kind: EditKind,
}

/// The editor's line model: one `Vec<u8>` per line, no embedded `\n`.
// The bools are independent operator toggles / status flags (nano options),
// not an encoded state machine.
#[allow(clippy::struct_excessive_bools)]
pub struct EditorBuffer {
    lines: Vec<Vec<u8>>,
    /// Sum of all line lengths (newlines excluded). Saved size is
    /// `total_bytes + lines.len()` (one `\n` per line, including the last).
    total_bytes: usize,
    /// Byte column within `cursor_y`'s line; always `<= line.len()` after any
    /// public operation (vertical moves clamp it).
    pub cursor_x: usize,
    /// Current line index; always `< lines.len()` after any public operation.
    pub cursor_y: usize,
    /// First visible line; maintained by [`EditorBuffer::scroll`].
    pub row_offset: usize,
    /// First visible DISPLAY column of the cursor line (nano scrolls only the
    /// line the cursor is on; every other line renders from column 0).
    pub col_offset: usize,
    /// True when the buffer differs from the last saved/loaded state. Undo
    /// back to the saved state clears it again.
    pub modified: bool,
    /// Load hit `EDITOR_MAX_BYTES` / `EDITOR_MAX_LINE`: saving would drop
    /// content that is still in the file on disk.
    pub truncated: bool,
    /// Enter copies the current line's leading whitespace (M-I toggles).
    pub auto_indent: bool,
    /// 0 = Tab inserts a hard `\t`; N = Tab inserts spaces to the next
    /// multiple of N and Backspace in leading spaces removes one level.
    pub tab_spaces: usize,
    /// Set by the CLI between bracketed-paste markers: auto-indent and soft
    /// tabs are suspended so pasted text lands byte-for-byte.
    pub paste_mode: bool,
    /// Lines moved per PageUp/PageDown. Defaults to `EDITOR_PAGE_ROWS`; the
    /// CLI sets it to the text-row count of the measured terminal so a page
    /// still lands on a repaint boundary on windows larger than 80x24.
    pub page_rows: usize,
    /// Sticky display column for vertical motion (None = use the cursor's).
    want_col: Option<usize>,
    undo: Vec<UndoEntry>,
    redo: Vec<UndoEntry>,
    /// `undo.len()` at the last save; None once that state is unreachable.
    saved_depth: Option<usize>,
    /// The next edit may merge into the top undo entry.
    coalesce_ok: bool,
    /// nano cut buffer: whole lines, each terminated by `\n`.
    cut_buffer: Vec<u8>,
    /// Consecutive ^K / M-6 accumulate into `cut_buffer`; the CLI breaks the
    /// chain on any other key via [`EditorBuffer::end_cut_chain`].
    cut_chain: bool,
}

impl EditorBuffer {
    /// Build a buffer from file bytes: split on `\n`, strip one trailing `\r`
    /// per line (CRLF tolerance), truncate lines at `EDITOR_MAX_LINE`, and
    /// stop loading once `EDITOR_MAX_BYTES` of content is reached -- the tail
    /// of an oversized file is dropped rather than failing the open (an
    /// interactive editor must always come up), and `truncated` records it.
    pub fn from_bytes(data: &[u8]) -> EditorBuffer {
        let mut lines: Vec<Vec<u8>> = Vec::new();
        let mut total_bytes = 0usize;
        let mut truncated = false;
        let mut start = 0usize;
        let mut i = 0usize;
        while i < data.len() && total_bytes < EDITOR_MAX_BYTES {
            if data[i] == b'\n' {
                truncated |= push_line(&mut lines, &mut total_bytes, &data[start..i]);
                i += 1;
                start = i;
            } else {
                i += 1;
            }
        }
        // A trailing `\n` terminates the last line; it does not create an
        // extra empty one ("a\n" loads as one line, saving writes "a\n").
        if start < data.len() {
            if total_bytes < EDITOR_MAX_BYTES {
                truncated |= push_line(&mut lines, &mut total_bytes, &data[start..]);
            } else {
                truncated = true;
            }
        }
        if lines.is_empty() {
            lines.push(Vec::new());
        }
        EditorBuffer {
            lines,
            total_bytes,
            cursor_x: 0,
            cursor_y: 0,
            row_offset: 0,
            col_offset: 0,
            modified: false,
            truncated,
            auto_indent: true,
            tab_spaces: 0,
            paste_mode: false,
            page_rows: EDITOR_PAGE_ROWS,
            want_col: None,
            undo: Vec::new(),
            redo: Vec::new(),
            saved_depth: Some(0),
            coalesce_ok: false,
            cut_buffer: Vec::new(),
            cut_chain: false,
        }
    }

    /// Serialize back to file bytes: lines joined with `\n`, with a trailing
    /// newline at EOF (nano behavior -- a text file ends with a newline).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.total_bytes + self.lines.len());
        for line in &self.lines {
            out.extend_from_slice(line);
            out.push(b'\n');
        }
        out
    }

    /// The CLI saved `to_bytes()` successfully: this state is now "clean",
    /// and undoing back to it later clears `modified` again.
    pub fn mark_saved(&mut self) {
        self.saved_depth = Some(self.undo.len());
        self.modified = false;
        self.truncated = false;
        self.coalesce_ok = false;
    }

    // ── editing ─────────────────────────────────────────────────────────────

    /// Insert one byte at the cursor and advance past it. Refused (no-op)
    /// when the line is at `EDITOR_MAX_LINE` or the buffer at
    /// `EDITOR_MAX_BYTES` saved size.
    pub fn insert_char(&mut self, c: u8) {
        if self.saved_len() >= EDITOR_MAX_BYTES {
            return;
        }
        let (y, x) = self.cursor();
        if self.lines[y].len() >= EDITOR_MAX_LINE {
            return;
        }
        self.apply(y, x, y, x, &[c], EditKind::Typing);
    }

    /// Tab key: a hard `\t`, or (soft tabs, outside paste) spaces up to the
    /// next multiple of `tab_spaces` display columns.
    pub fn insert_tab(&mut self) {
        if self.tab_spaces == 0 || self.paste_mode {
            self.insert_char(b'\t');
            return;
        }
        let (y, x) = self.cursor();
        let col = display_col(&self.lines[y], x);
        let n = self.tab_spaces - (col % self.tab_spaces);
        if self.saved_len() + n > EDITOR_MAX_BYTES || self.lines[y].len() + n > EDITOR_MAX_LINE {
            return;
        }
        let spaces = alloc::vec![b' '; n];
        self.apply(y, x, y, x, &spaces, EditKind::Typing);
    }

    /// Split the current line at the cursor (Enter). With `auto_indent` the
    /// new line starts with the current line's leading whitespace, plus one
    /// soft-tab level after a trailing `:` (Python block opener). Refused
    /// when the extra newline byte would push the saved size past
    /// `EDITOR_MAX_BYTES`.
    pub fn insert_newline(&mut self) {
        if self.saved_len() >= EDITOR_MAX_BYTES {
            return;
        }
        let (y, x) = self.cursor();
        let mut text = Vec::with_capacity(16);
        text.push(b'\n');
        if self.auto_indent && !self.paste_mode {
            let line = &self.lines[y];
            let head = &line[..x];
            let ws = head
                .iter()
                .take_while(|&&b| b == b' ' || b == b'\t')
                .count();
            text.extend_from_slice(&head[..ws]);
            if self.tab_spaces > 0 {
                let trimmed = trim_trailing_ws(head);
                if trimmed.last() == Some(&b':') {
                    text.extend(core::iter::repeat_n(b' ', self.tab_spaces));
                }
            }
            let tail_len = line.len() - x;
            if self.saved_len() + text.len() > EDITOR_MAX_BYTES
                || tail_len + text.len() - 1 > EDITOR_MAX_LINE
            {
                text.truncate(1);
            }
        }
        self.apply(y, x, y, x, &text, EditKind::Other);
    }

    /// Delete the char before the cursor; at column 0, join the current line
    /// onto the end of the previous one. With soft tabs, Backspace inside
    /// pure leading spaces removes back to the previous tab stop.
    pub fn backspace(&mut self) {
        let (y, x) = self.cursor();
        if x > 0 {
            let line = &self.lines[y];
            let start = if self.tab_spaces > 0
                && !self.paste_mode
                && line[..x].iter().all(|&b| b == b' ')
            {
                let n = match x % self.tab_spaces {
                    0 => self.tab_spaces,
                    r => r,
                };
                x - n
            } else {
                uw::prev_char_boundary(line, x)
            };
            self.apply(y, start, y, x, &[], EditKind::Backspace);
        } else if y > 0 {
            let prev_len = self.lines[y - 1].len();
            self.apply(y - 1, prev_len, y, 0, &[], EditKind::Backspace);
        }
    }

    /// Delete the char under the cursor (Delete key); at end of line, join
    /// the next line onto the current one.
    pub fn delete_forward(&mut self) {
        let (y, x) = self.cursor();
        let len = self.lines[y].len();
        if x < len {
            let end = uw::next_char_boundary(&self.lines[y], x);
            self.apply(y, x, y, end, &[], EditKind::DeleteForward);
        } else if y + 1 < self.lines.len() {
            self.apply(y, x, y + 1, 0, &[], EditKind::DeleteForward);
        }
    }

    /// ^K: remove the current line entirely and add it to the cut buffer
    /// (consecutive cuts accumulate, nano-style). Returns the line's text.
    /// The buffer invariant (>= 1 line) is preserved by leaving one empty
    /// line behind when the only line is cut.
    pub fn cut_line(&mut self) -> Vec<u8> {
        let (y, _) = self.cursor();
        let text = self.lines[y].clone();
        let n = self.lines.len();
        let mut entry = text.clone();
        entry.push(b'\n');
        let cutting_last_line = y + 1 == n && y > 0;
        if !self.cut_chain {
            self.cut_buffer.clear();
        }
        if cutting_last_line {
            // Repeated ^K at the bottom walks UPWARD (the cursor lands on
            // the new last line), so prepend to keep file order.
            let mut joined = entry;
            joined.extend_from_slice(&self.cut_buffer);
            self.cut_buffer = joined;
        } else {
            self.cut_buffer.extend_from_slice(&entry);
        }
        self.cut_chain = true;

        if y + 1 < n {
            self.apply(y, 0, y + 1, 0, &[], EditKind::Other);
        } else if y > 0 {
            // Last line: remove it with the newline before it; the cursor
            // parks at the end of the new last line so ^U pastes it back
            // below (see `paste`).
            let prev_len = self.lines[y - 1].len();
            let len = self.lines[y].len();
            self.apply(y - 1, prev_len, y, len, &[], EditKind::Other);
        } else if !text.is_empty() {
            self.apply(0, 0, 0, text.len(), &[], EditKind::Other);
        } else {
            self.cursor_x = 0;
        }
        text
    }

    /// M-6: copy the current line into the cut buffer (accumulating like ^K)
    /// and step down one line so repeated presses copy a block.
    pub fn copy_line(&mut self) {
        let (y, _) = self.cursor();
        if !self.cut_chain {
            self.cut_buffer.clear();
        }
        let line = self.lines[y].clone();
        self.cut_buffer.extend_from_slice(&line);
        self.cut_buffer.push(b'\n');
        self.cut_chain = true;
        if y + 1 < self.lines.len() {
            self.cursor_y = y + 1;
            self.cursor_x = 0;
        }
        self.want_col = None;
        self.coalesce_ok = false;
    }

    /// Break the cut-accumulation chain (the CLI calls this for every key
    /// that is not ^K / M-6).
    pub fn end_cut_chain(&mut self) {
        self.cut_chain = false;
    }

    /// Bytes currently held by the cut buffer (whole lines, `\n`-terminated).
    pub fn cut_buffer(&self) -> &[u8] {
        &self.cut_buffer
    }

    /// ^U: insert the cut buffer's lines ABOVE the cursor line (cursor ends
    /// on the line it was on, now shifted down). Exception: at the end of
    /// the last line the lines go BELOW -- that is where ^K on the last line
    /// leaves the cursor, so cut-then-paste round-trips anywhere. Returns
    /// false (no-op) when the cut buffer is empty or the paste would exceed
    /// `EDITOR_MAX_BYTES`.
    pub fn paste(&mut self) -> bool {
        if self.cut_buffer.is_empty() || self.saved_len() + self.cut_buffer.len() > EDITOR_MAX_BYTES
        {
            return false;
        }
        let text = self.cut_buffer.clone();
        let (y, x) = self.cursor();
        let len = self.lines[y].len();
        if y + 1 == self.lines.len() && x == len && len > 0 {
            let mut below = Vec::with_capacity(text.len());
            below.push(b'\n');
            below.extend_from_slice(&text[..text.len() - 1]);
            self.apply(y, len, y, len, &below, EditKind::Other);
        } else {
            self.apply(y, 0, y, 0, &text, EditKind::Other);
        }
        true
    }

    /// Replace `len` bytes at the cursor with `with` (one undo step); the
    /// cursor ends after the replacement. Used by search-and-replace.
    pub fn replace_at_cursor(&mut self, len: usize, with: &[u8]) {
        let (y, x) = self.cursor();
        let end = (x + len).min(self.lines[y].len());
        self.apply(y, x, y, end, with, EditKind::Other);
    }

    /// Replace the whole lines `start..end` with `text` (lines separated by
    /// `\n`, no trailing newline) as ONE undo step. `start == end` inserts
    /// `text` as new lines before line `start` (`start == line_count()`
    /// appends); an empty `text` with a non-empty range deletes the lines.
    /// The cursor ends after the new text. Returns false (no-op) when the
    /// result would exceed `EDITOR_MAX_BYTES` or hold a line longer than
    /// `EDITOR_MAX_LINE`. Used by the Ask-AI panel to apply an accepted edit.
    pub fn replace_lines(&mut self, start: usize, end: usize, text: &[u8]) -> bool {
        let n = self.lines.len();
        let start = start.min(n);
        let end = end.clamp(start, n);
        let removed: usize = self.lines[start..end].iter().map(|l| l.len() + 1).sum();
        if self.saved_len() - removed + text.len() + 1 > EDITOR_MAX_BYTES
            || text
                .split(|&b| b == b'\n')
                .any(|l| l.len() > EDITOR_MAX_LINE)
        {
            return false;
        }
        if start == end {
            if start < n {
                let mut above = text.to_vec();
                above.push(b'\n');
                self.apply(start, 0, start, 0, &above, EditKind::Other);
                // `apply` leaves the cursor on the line pushed down; end on
                // the last inserted line instead.
                self.cursor_y = start + text.split(|&b| b == b'\n').count() - 1;
                self.cursor_x = self.lines[self.cursor_y].len();
            } else {
                let len = self.lines[n - 1].len();
                let mut below = Vec::with_capacity(text.len() + 1);
                below.push(b'\n');
                below.extend_from_slice(text);
                self.apply(n - 1, len, n - 1, len, &below, EditKind::Other);
            }
        } else if !text.is_empty() {
            let len = self.lines[end - 1].len();
            self.apply(start, 0, end - 1, len, text, EditKind::Other);
        } else if end < n {
            self.apply(start, 0, end, 0, b"", EditKind::Other);
        } else if start > 0 {
            let from = self.lines[start - 1].len();
            let len = self.lines[end - 1].len();
            self.apply(start - 1, from, end - 1, len, b"", EditKind::Other);
        } else {
            let len = self.lines[end - 1].len();
            self.apply(0, 0, end - 1, len, b"", EditKind::Other);
        }
        true
    }

    // ── undo / redo ─────────────────────────────────────────────────────────

    /// Revert the most recent edit (^Z / M-U). False when history is empty.
    pub fn undo(&mut self) -> bool {
        let Some(entry) = self.undo.pop() else {
            return false;
        };
        let (ey, ex) = end_of(entry.y, entry.x, &entry.inserted);
        self.raw_delete(entry.y, entry.x, ey, ex);
        self.raw_insert(entry.y, entry.x, &entry.removed);
        (self.cursor_x, self.cursor_y) = entry.before;
        self.redo.push(entry);
        self.after_history();
        true
    }

    /// Re-apply the most recently undone edit (M-E). False when none.
    pub fn redo(&mut self) -> bool {
        let Some(entry) = self.redo.pop() else {
            return false;
        };
        let (ey, ex) = end_of(entry.y, entry.x, &entry.removed);
        self.raw_delete(entry.y, entry.x, ey, ex);
        self.raw_insert(entry.y, entry.x, &entry.inserted);
        (self.cursor_x, self.cursor_y) = entry.after;
        self.undo.push(entry);
        self.after_history();
        true
    }

    // ── motion ──────────────────────────────────────────────────────────────

    /// Cursor motion. Vertical moves keep a sticky display column (nano /
    /// every GUI editor: moving through a short line and back returns to
    /// the original column); Left at column 0 wraps to the end of the
    /// previous line and Right at end of line wraps to the start of the
    /// next. Horizontal moves step whole UTF-8 chars.
    pub fn move_cursor(&mut self, key: Key) {
        self.coalesce_ok = false;
        let n = self.lines.len();
        match key {
            Key::ArrowUp if self.cursor_y > 0 => self.vertical_to(self.cursor_y - 1),
            Key::ArrowDown if self.cursor_y + 1 < n => self.vertical_to(self.cursor_y + 1),
            Key::PageUp => self.vertical_to(self.cursor_y.saturating_sub(self.page_rows.max(1))),
            Key::PageDown => {
                self.vertical_to((self.cursor_y + self.page_rows.max(1)).min(n - 1));
            }
            Key::ArrowLeft => {
                self.clamp_x();
                if self.cursor_x > 0 {
                    self.cursor_x =
                        uw::prev_char_boundary(&self.lines[self.cursor_y], self.cursor_x);
                } else if self.cursor_y > 0 {
                    self.cursor_y -= 1;
                    self.cursor_x = self.lines[self.cursor_y].len();
                }
                self.want_col = None;
            }
            Key::ArrowRight => {
                self.clamp_x();
                let line_len = self.lines[self.cursor_y].len();
                if self.cursor_x < line_len {
                    self.cursor_x =
                        uw::next_char_boundary(&self.lines[self.cursor_y], self.cursor_x);
                } else if self.cursor_y + 1 < n {
                    self.cursor_y += 1;
                    self.cursor_x = 0;
                }
                self.want_col = None;
            }
            Key::Home => {
                // Smart Home: first press goes to the first non-blank, a
                // second press (already there) goes to column 0.
                let line = &self.lines[self.cursor_y];
                let indent = line
                    .iter()
                    .take_while(|&&b| b == b' ' || b == b'\t')
                    .count();
                self.cursor_x = if self.cursor_x == indent { 0 } else { indent };
                self.want_col = None;
            }
            Key::End => {
                self.cursor_x = self.lines[self.cursor_y].len();
                self.want_col = None;
            }
            Key::WordLeft => {
                self.word_left();
                self.want_col = None;
            }
            Key::WordRight => {
                self.word_right();
                self.want_col = None;
            }
            Key::BufferStart => {
                self.cursor_y = 0;
                self.cursor_x = 0;
                self.want_col = None;
            }
            Key::BufferEnd => {
                self.cursor_y = n - 1;
                self.cursor_x = self.lines[n - 1].len();
                self.want_col = None;
            }
            _ => {}
        }
    }

    /// Jump to 1-based `line` (clamped) and 1-based character `col`
    /// (clamped to the line; None = column 1).
    pub fn goto(&mut self, line: usize, col: Option<usize>) {
        self.coalesce_ok = false;
        self.cursor_y = line.saturating_sub(1).min(self.lines.len() - 1);
        let target = col.unwrap_or(1).saturating_sub(1);
        let text = &self.lines[self.cursor_y];
        let mut x = 0usize;
        let mut chars = 0usize;
        while x < text.len() && chars < target {
            x = uw::next_char_boundary(text, x);
            chars += 1;
        }
        self.cursor_x = x;
        self.want_col = None;
    }

    // ── search ──────────────────────────────────────────────────────────────

    /// ^W: move the cursor to the next ASCII-case-insensitive match of
    /// `needle` after the cursor, wrapping past EOF. Returns `Some(wrapped)`
    /// on a hit (`wrapped` = the match is at/before the cursor, including
    /// "the only match is the one under the cursor"), None on a miss.
    pub fn find(&mut self, needle: &[u8]) -> Option<bool> {
        let (y, x) = self.cursor();
        let (hit, wrapped) = if let Some(hit) = self.find_from(y, x, needle, false) {
            (hit, false)
        } else {
            // No hit after the cursor; the wrapped search from the top can
            // only land at/before it (a later hit would have been found).
            (self.find_from(0, 0, needle, true)?, true)
        };
        self.cursor_y = hit.0;
        self.cursor_x = hit.1;
        self.want_col = None;
        self.coalesce_ok = false;
        Some(wrapped)
    }

    /// First match at or after (`inclusive`) / strictly after `(y, x)`, up
    /// to EOF; no wrap. Matches never span lines.
    pub fn find_from(
        &self,
        y: usize,
        x: usize,
        needle: &[u8],
        inclusive: bool,
    ) -> Option<(usize, usize)> {
        if needle.is_empty() || needle.contains(&b'\n') {
            return None;
        }
        let mut row = y;
        let mut start = if inclusive {
            x
        } else {
            uw::next_char_boundary(self.line(y), x)
        };
        while row < self.lines.len() {
            let line = &self.lines[row];
            if line.len() >= needle.len() {
                let mut i = start;
                while i + needle.len() <= line.len() {
                    if line[i..i + needle.len()].eq_ignore_ascii_case(needle) {
                        return Some((row, i));
                    }
                    i += 1;
                }
            }
            row += 1;
            start = 0;
        }
        None
    }

    // ── viewport / rendering ────────────────────────────────────────────────

    /// Slide the viewport so the cursor is visible: up when the cursor is
    /// above `row_offset`, down when it is at/past `row_offset +
    /// screen_rows`, and likewise for `col_offset` (display columns of the
    /// cursor line) against `screen_cols`.
    pub fn scroll(&mut self, screen_rows: usize, screen_cols: usize) {
        if screen_rows == 0 || screen_cols == 0 {
            return;
        }
        if self.cursor_y < self.row_offset {
            self.row_offset = self.cursor_y;
        } else if self.cursor_y >= self.row_offset + screen_rows {
            self.row_offset = self.cursor_y + 1 - screen_rows;
        }
        let col = self.cursor_display_col();
        if col < self.col_offset {
            self.col_offset = col;
        } else if col >= self.col_offset + screen_cols {
            self.col_offset = col + 1 - screen_cols;
        }
    }

    /// Display column (terminal cells from the line start) of the cursor.
    /// A cursor past the end of its line (only reachable by assigning the
    /// pub fields directly) counts one virtual cell per missing byte, so the
    /// viewport math stays monotonic.
    pub fn cursor_display_col(&self) -> usize {
        let line = self.line(self.cursor_y);
        display_col(line, self.cursor_x.min(line.len())) + self.cursor_x.saturating_sub(line.len())
    }

    /// 1-based character (not byte, not cell) column of the cursor -- what
    /// the status bar shows.
    pub fn cursor_char_col(&self) -> usize {
        let line = self.line(self.cursor_y);
        let x = self.cursor_x.min(line.len());
        line[..x]
            .iter()
            .filter(|&&b| !uw::is_continuation(b))
            .count()
            + 1
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// The content of line `y` (without newline), or an empty slice when `y`
    /// is out of range -- the renderer asks for rows past EOF every frame.
    pub fn line(&self, y: usize) -> &[u8] {
        self.lines.get(y).map_or(&[], Vec::as_slice)
    }

    /// Size `to_bytes()` will produce; the byte cap is enforced against this
    /// so the cap covers the newlines a save would add, not just content.
    pub fn saved_len(&self) -> usize {
        self.total_bytes + self.lines.len()
    }

    // ── internals ───────────────────────────────────────────────────────────

    fn cursor(&mut self) -> (usize, usize) {
        self.clamp_cursor();
        (self.cursor_y, self.cursor_x)
    }

    fn clamp_cursor(&mut self) {
        if self.cursor_y >= self.lines.len() {
            self.cursor_y = self.lines.len() - 1;
        }
        self.clamp_x();
    }

    fn clamp_x(&mut self) {
        let len = self.lines[self.cursor_y].len();
        if self.cursor_x > len {
            self.cursor_x = len;
        }
    }

    fn vertical_to(&mut self, y: usize) {
        let col = match self.want_col {
            Some(col) => col,
            None => self.cursor_display_col(),
        };
        self.cursor_y = y;
        self.cursor_x = x_for_display_col(&self.lines[y], col);
        self.want_col = Some(col);
    }

    fn word_left(&mut self) {
        self.clamp_x();
        if self.cursor_x == 0 {
            if self.cursor_y > 0 {
                self.cursor_y -= 1;
                self.cursor_x = self.lines[self.cursor_y].len();
            }
            return;
        }
        let line = &self.lines[self.cursor_y];
        let mut x = self.cursor_x;
        while x > 0 && !is_word_byte(line[x - 1]) {
            x -= 1;
        }
        while x > 0 && is_word_byte(line[x - 1]) {
            x -= 1;
        }
        self.cursor_x = uw::floor_char_boundary(line, x);
    }

    fn word_right(&mut self) {
        self.clamp_x();
        let line = &self.lines[self.cursor_y];
        if self.cursor_x >= line.len() {
            if self.cursor_y + 1 < self.lines.len() {
                self.cursor_y += 1;
                self.cursor_x = 0;
            }
            return;
        }
        let mut x = self.cursor_x;
        while x < line.len() && is_word_byte(line[x]) {
            x += 1;
        }
        while x < line.len() && !is_word_byte(line[x]) {
            x += 1;
        }
        self.cursor_x = uw::floor_char_boundary(line, x);
    }

    /// The single mutation primitive: replace `(sy,sx)..(ey,ex)` with `text`,
    /// put the cursor after the inserted text, and record an undo entry.
    fn apply(&mut self, sy: usize, sx: usize, ey: usize, ex: usize, text: &[u8], kind: EditKind) {
        let before = (self.cursor_x, self.cursor_y);
        let removed = self.raw_delete(sy, sx, ey, ex);
        let (ny, nx) = self.raw_insert(sy, sx, text);
        self.cursor_y = ny;
        self.cursor_x = nx;
        self.want_col = None;
        self.record(sy, sx, removed, text.to_vec(), before, kind);
        self.modified = true;
    }

    fn record(
        &mut self,
        y: usize,
        x: usize,
        removed: Vec<u8>,
        inserted: Vec<u8>,
        before: (usize, usize),
        kind: EditKind,
    ) {
        let after = (self.cursor_x, self.cursor_y);
        self.redo.clear();
        if self.saved_depth.is_some_and(|d| d > self.undo.len()) {
            self.saved_depth = None;
        }
        if self.coalesce_ok {
            if let Some(last) = self.undo.last_mut() {
                match kind {
                    EditKind::Typing
                        if last.kind == EditKind::Typing
                            && removed.is_empty()
                            && end_of(last.y, last.x, &last.inserted) == (y, x) =>
                    {
                        last.inserted.extend_from_slice(&inserted);
                        last.after = after;
                        return;
                    }
                    EditKind::Backspace
                        if last.kind == EditKind::Backspace
                            && inserted.is_empty()
                            && end_of(y, x, &removed) == (last.y, last.x) =>
                    {
                        let mut joined = removed;
                        joined.extend_from_slice(&last.removed);
                        last.removed = joined;
                        last.y = y;
                        last.x = x;
                        last.after = after;
                        return;
                    }
                    EditKind::DeleteForward
                        if last.kind == EditKind::DeleteForward
                            && inserted.is_empty()
                            && (last.y, last.x) == (y, x) =>
                    {
                        last.removed.extend_from_slice(&removed);
                        last.after = after;
                        return;
                    }
                    _ => {}
                }
            }
        }
        self.undo.push(UndoEntry {
            y,
            x,
            removed,
            inserted,
            before,
            after,
            kind,
        });
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
            self.saved_depth = match self.saved_depth {
                Some(0) | None => None,
                Some(d) => Some(d - 1),
            };
        }
        self.coalesce_ok = kind != EditKind::Other;
    }

    fn after_history(&mut self) {
        self.clamp_cursor();
        self.modified = self.saved_depth != Some(self.undo.len());
        self.coalesce_ok = false;
        self.want_col = None;
    }

    /// Insert `text` (may contain `\n`) at `(y, x)` without caps or undo;
    /// returns the position just past it.
    fn raw_insert(&mut self, y: usize, x: usize, text: &[u8]) -> (usize, usize) {
        if text.is_empty() {
            return (y, x);
        }
        let tail = self.lines[y].split_off(x);
        let mut parts = text.split(|&b| b == b'\n');
        if let Some(first) = parts.next() {
            self.lines[y].extend_from_slice(first);
        }
        let new_lines: Vec<Vec<u8>> = parts.map(<[u8]>::to_vec).collect();
        let added = new_lines.len();
        let at = y + 1;
        self.lines.splice(at..at, new_lines);
        let ey = y + added;
        let ex = self.lines[ey].len();
        self.lines[ey].extend_from_slice(&tail);
        self.total_bytes += text.len() - added;
        (ey, ex)
    }

    /// Remove `(y0,x0)..(y1,x1)` without undo; returns the removed text with
    /// `\n` at each joined line break.
    fn raw_delete(&mut self, y0: usize, x0: usize, y1: usize, x1: usize) -> Vec<u8> {
        if y0 == y1 {
            if x0 >= x1 {
                return Vec::new();
            }
            let removed: Vec<u8> = self.lines[y0].drain(x0..x1).collect();
            self.total_bytes -= removed.len();
            return removed;
        }
        let mut removed = Vec::new();
        removed.extend_from_slice(&self.lines[y0][x0..]);
        for line in &self.lines[y0 + 1..y1] {
            removed.push(b'\n');
            removed.extend_from_slice(line);
        }
        removed.push(b'\n');
        removed.extend_from_slice(&self.lines[y1][..x1]);
        let tail = self.lines[y1][x1..].to_vec();
        self.lines[y0].truncate(x0);
        self.lines[y0].extend_from_slice(&tail);
        self.lines.drain(y0 + 1..=y1);
        self.total_bytes -= removed.len() - (y1 - y0);
        removed
    }
}

/// Position just past `text` inserted at `(y, x)`.
fn end_of(y: usize, x: usize, text: &[u8]) -> (usize, usize) {
    match text.iter().rposition(|&b| b == b'\n') {
        None => (y, x + text.len()),
        Some(last_nl) => {
            let newlines = text
                .iter()
                .fold(0usize, |n, &b| n + usize::from(b == b'\n'));
            (y + newlines, text.len() - last_nl - 1)
        }
    }
}

fn trim_trailing_ws(s: &[u8]) -> &[u8] {
    let mut end = s.len();
    while end > 0 && (s[end - 1] == b' ' || s[end - 1] == b'\t') {
        end -= 1;
    }
    &s[..end]
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// Append one loaded line to the buffer, applying the per-line and total
/// caps and stripping a single trailing `\r`. Returns true when the line
/// was truncated.
fn push_line(lines: &mut Vec<Vec<u8>>, total_bytes: &mut usize, raw: &[u8]) -> bool {
    let mut line = raw;
    if let Some((&b'\r', rest)) = line.split_last() {
        line = rest;
    }
    let remaining = EDITOR_MAX_BYTES.saturating_sub(*total_bytes);
    let take = uw::floor_char_boundary(line, line.len().min(EDITOR_MAX_LINE).min(remaining));
    let mut v = Vec::with_capacity(take);
    v.extend_from_slice(&line[..take]);
    *total_bytes += take;
    lines.push(v);
    take < line.len()
}

// ── display-column model ────────────────────────────────────────────────────

/// How one unit of a line is drawn.
#[derive(Copy, Clone, PartialEq, Eq)]
enum Glyph {
    /// `\t`: blanks to the next tab stop.
    Tab,
    /// C0 control / DEL: drawn as `^X` (two cells).
    Control(u8),
    /// Invalid UTF-8 byte, or a C1 control (U+0080..=U+009F, which some
    /// terminals would EXECUTE, e.g. U+009B = CSI): drawn as U+FFFD.
    Replacement,
    /// A well-formed char, emitted as its own bytes.
    Raw,
}

/// One rendered unit at byte `i`: (bytes consumed, cells covered, glyph).
fn cell_at(line: &[u8], i: usize, col: usize) -> (usize, usize, Glyph) {
    let b = line[i];
    if b == b'\t' {
        return (1, TAB_WIDTH - (col % TAB_WIDTH), Glyph::Tab);
    }
    if b < 0x20 || b == 0x7f {
        return (1, 2, Glyph::Control(b));
    }
    match uw::decode_char_at(line, i) {
        Some((ch, len)) if !(0x80..=0x9f).contains(&(ch as u32)) => {
            (len, uw::char_width(ch), Glyph::Raw)
        }
        Some((_, len)) => (len, 1, Glyph::Replacement),
        None => (1, 1, Glyph::Replacement),
    }
}

/// Display column of byte offset `x` in `line` (tabs expanded, controls as
/// two cells, wide chars as two).
pub fn display_col(line: &[u8], x: usize) -> usize {
    let mut col = 0usize;
    let mut i = 0usize;
    let end = x.min(line.len());
    while i < end {
        let (len, width, _) = cell_at(line, i, col);
        col += width;
        i += len;
    }
    col
}

/// Byte offset of the last char boundary whose display column is <= `col`.
pub fn x_for_display_col(line: &[u8], col: usize) -> usize {
    let mut at = 0usize;
    let mut i = 0usize;
    while i < line.len() {
        let (len, width, _) = cell_at(line, i, at);
        if at + width > col {
            break;
        }
        at += width;
        i += len;
    }
    i
}

/// Render the cells `[start_col, start_col + width)` of `line` into `out` as
/// terminal bytes. Tabs become spaces, control bytes `^X`, invalid UTF-8
/// U+FFFD, and a wide char cut by either edge becomes spaces. When the line
/// continues past the right edge the last cell is a `>` marker (so callers
/// keep the cursor within `width - 1` cells -- see `scroll`). Emits at most
/// `width` cells; never pads the remainder (callers erase with `ESC[K`).
pub fn render_line(line: &[u8], start_col: usize, width: usize, out: &mut Vec<u8>) {
    render_line_styled(line, None, start_col, width, out);
}

/// Per-byte colour classes for one line plus the class -> SGR-params map.
pub type LineStyles<'a> = (&'a [u8], fn(u8) -> &'static [u8]);

/// [`render_line`] with per-byte colour classes (`syntax::Class` values,
/// one per byte of `line`; missing entries count as 0 = default). An SGR
/// sequence is emitted only where the visible class changes, and colour is
/// reset before the `>` overflow marker and at the end of the line, so the
/// CLI's row diff stays byte-stable. `sgr` maps a class to its SGR params
/// (empty = default) -- passed in so this module stays independent of the
/// highlighter.
pub fn render_line_styled(
    line: &[u8],
    styles: Option<LineStyles<'_>>,
    start_col: usize,
    width: usize,
    out: &mut Vec<u8>,
) {
    if width == 0 {
        return;
    }
    let mut current = 0u8;
    let mut set_style = |out: &mut Vec<u8>, class: u8| {
        if class == current {
            return;
        }
        out.extend_from_slice(b"\x1b[0");
        if let Some((_, sgr)) = styles {
            let params = sgr(class);
            if !params.is_empty() {
                out.push(b';');
                out.extend_from_slice(params);
            }
        }
        out.push(b'm');
        current = class;
    };
    let overflow = display_col(line, line.len()) > start_col + width;
    let avail = if overflow { width - 1 } else { width };
    let end_col = start_col + avail;
    let mut col = 0usize;
    let mut drawn = 0usize;
    let mut i = 0usize;
    while i < line.len() && col < end_col {
        let (len, cells, glyph) = cell_at(line, i, col);
        let next = col + cells;
        if next <= start_col {
            // Entirely left of the viewport.
        } else if col < start_col || next > end_col {
            // Cut by an edge: blank the visible part.
            let visible = next.min(end_col) - col.max(start_col);
            out.extend(core::iter::repeat_n(b' ', visible));
            drawn += visible;
        } else {
            if let Some((classes, _)) = styles {
                set_style(out, classes.get(i).copied().unwrap_or(0));
            }
            match glyph {
                Glyph::Tab => out.extend(core::iter::repeat_n(b' ', cells)),
                Glyph::Control(b) => {
                    out.push(b'^');
                    out.push(b ^ 0x40);
                }
                Glyph::Replacement => out.extend_from_slice("\u{FFFD}".as_bytes()),
                Glyph::Raw => out.extend_from_slice(&line[i..i + len]),
            }
            drawn += cells;
        }
        col = next;
        i += len;
    }
    set_style(out, 0);
    if overflow {
        out.extend(core::iter::repeat_n(b' ', avail.saturating_sub(drawn)));
        out.push(b'>');
    }
}

// ── search-and-replace session ──────────────────────────────────────────────

/// Interactive replace state (^\ / M-R): walks matches from the cursor to
/// EOF, wraps once to the top, and stops on reaching the starting point, so
/// a replacement that contains the needle ("a" -> "aa") cannot loop.
pub struct Replacer {
    needle: Vec<u8>,
    with: Vec<u8>,
    start: (usize, usize),
    pos: (usize, usize),
    inclusive: bool,
    wrapped: bool,
    /// Replacements made so far.
    pub count: usize,
}

impl Replacer {
    pub fn new(buf: &EditorBuffer, needle: &[u8], with: &[u8]) -> Replacer {
        let start = (buf.cursor_y, buf.cursor_x);
        Replacer {
            needle: needle.to_vec(),
            with: with.to_vec(),
            start,
            pos: start,
            inclusive: true,
            wrapped: false,
            count: 0,
        }
    }

    /// Move the cursor to the next match; false when the walk is done.
    pub fn next(&mut self, buf: &mut EditorBuffer) -> bool {
        let mut hit = buf.find_from(self.pos.0, self.pos.1, &self.needle, self.inclusive);
        if hit.is_none() && !self.wrapped {
            self.wrapped = true;
            hit = buf.find_from(0, 0, &self.needle, true);
        }
        let Some(at) = hit else {
            return false;
        };
        if self.wrapped && at >= self.start {
            return false;
        }
        buf.cursor_y = at.0;
        buf.cursor_x = at.1;
        buf.want_col = None;
        self.pos = at;
        true
    }

    /// Replace the match under the cursor (found by `next`).
    pub fn replace(&mut self, buf: &mut EditorBuffer) {
        let (y, x) = self.pos;
        buf.replace_at_cursor(self.needle.len(), &self.with);
        self.count += 1;
        if self.wrapped && y == self.start.0 && x < self.start.1 {
            self.start.1 = (self.start.1 + self.with.len()).saturating_sub(self.needle.len());
        }
        self.pos = (buf.cursor_y, buf.cursor_x);
        self.inclusive = true;
    }

    /// Leave the match under the cursor and continue after it.
    pub fn skip(&mut self) {
        self.inclusive = false;
    }
}

// ── key decoding ────────────────────────────────────────────────────────────

/// Incremental parser state for terminal escape sequences.
#[derive(Copy, Clone, PartialEq, Eq)]
enum EscState {
    /// No sequence in progress.
    Idle,
    /// Received ESC; waiting for `[` (CSI), `O` (SS3) or a Meta key byte.
    Esc,
    /// Received `ESC [`; waiting for a final byte or a parameter digit.
    Csi,
    /// Received `ESC [ <digits>`; the accumulated parameter value
    /// (saturating -- 200/201 are the bracketed-paste markers).
    CsiParam(u8),
    /// Received `ESC [ <param> ; <digits>`: (param, modifier). Modifier 5 =
    /// Ctrl, 3 = Alt (xterm encoding).
    CsiMod(u8, u8),
    /// Inside a CSI sequence we do not understand; swallow bytes up to and
    /// including its final byte (0x40..=0x7e) so its parameters are not
    /// typed into the buffer.
    CsiSkip,
    /// Received `ESC O` (SS3); waiting for the final byte.
    Ss3,
}

/// Incremental escape-sequence decoder. Feed bytes one at a time through
/// [`decode_key`]; `None` means "sequence incomplete, keep feeding". A bare
/// ESC is buffered until the next byte either continues a sequence, names a
/// Meta key (`ESC u` = M-U), or is invalid; the CLI resolves a dangling ESC
/// with [`EscParser::flush`] after an idle timeout.
pub struct EscParser {
    state: EscState,
}

impl EscParser {
    pub const fn new() -> Self {
        EscParser {
            state: EscState::Idle,
        }
    }

    /// True while a sequence is half-received.
    pub fn pending(&self) -> bool {
        self.state != EscState::Idle
    }

    /// Input went idle mid-sequence: resolve it. A lone ESC becomes
    /// `Key::Escape`; a truncated CSI/SS3 becomes `Key::Unknown`.
    pub fn flush(&mut self) -> Option<Key> {
        let key = match self.state {
            EscState::Idle => return None,
            EscState::Esc => Key::Escape,
            _ => Key::Unknown,
        };
        self.reset();
        Some(key)
    }

    fn reset(&mut self) {
        self.state = EscState::Idle;
    }
}

impl Default for EscParser {
    fn default() -> Self {
        Self::new()
    }
}

fn csi_final(byte: u8) -> Option<Key> {
    Some(match byte {
        b'A' => Key::ArrowUp,
        b'B' => Key::ArrowDown,
        b'C' => Key::ArrowRight,
        b'D' => Key::ArrowLeft,
        b'H' => Key::Home,
        b'F' => Key::End,
        _ => return None,
    })
}

fn csi_tilde(param: u8) -> Key {
    match param {
        1 | 7 => Key::Home,
        4 | 8 => Key::End,
        3 => Key::Delete,
        5 => Key::PageUp,
        6 => Key::PageDown,
        200 => Key::PasteStart,
        201 => Key::PasteEnd,
        _ => Key::Unknown,
    }
}

/// Decode one input byte into a [`Key`], feeding the incremental escape
/// parser. Byte mapping:
///
///   * `0x7f` and `0x08` (^H, what many terminals send for Backspace) ->
///     Backspace
///   * `\r` / `\n` -> Enter (checked before the Ctrl range: ^M IS `\r`)
///   * `\t` -> `Char(b'\t')` (Tab inserts, nano-style)
///   * `0x01..=0x1a` -> `Ctrl(b'a' + byte - 1)`; `0x1c..=0x1f` -> `Ctrl` of
///     `\ ] ^ _`
///   * `0x1b` -> begins an escape sequence (returns `None` until resolved);
///     ESC + printable byte -> `Alt(byte)` (letters lowercased)
///   * `0x20..=0x7e` and `>= 0x80` -> `Char` (UTF-8 continuation bytes pass
///     through so non-Latin input survives, same rule as the CLI readline)
///   * anything else (NUL) -> Unknown
// One flat arm per parser state reads like the escape-sequence table it is;
// splitting it would scatter the state transitions.
#[allow(clippy::too_many_lines)]
pub fn decode_key(byte: u8, esc: &mut EscParser) -> Option<Key> {
    match esc.state {
        EscState::Idle => match byte {
            0x1b => {
                esc.state = EscState::Esc;
                None
            }
            0x7f | 0x08 => Some(Key::Backspace),
            b'\r' | b'\n' => Some(Key::Enter),
            b'\t' => Some(Key::Char(b'\t')),
            0x01..=0x1a => Some(Key::Ctrl(b'a' + byte - 1)),
            0x1c => Some(Key::Ctrl(b'\\')),
            0x1d => Some(Key::Ctrl(b']')),
            0x1e => Some(Key::Ctrl(b'^')),
            0x1f => Some(Key::Ctrl(b'_')),
            0x20..=0x7e => Some(Key::Char(byte)),
            _ if byte >= 0x80 => Some(Key::Char(byte)),
            _ => Some(Key::Unknown),
        },
        EscState::Esc => match byte {
            b'[' => {
                esc.state = EscState::Csi;
                None
            }
            b'O' => {
                esc.state = EscState::Ss3;
                None
            }
            // ESC ESC: the user pressed Escape twice; keep parsing so a
            // following `[` still starts a sequence.
            0x1b => None,
            0x20..=0x7e => {
                esc.reset();
                Some(Key::Alt(byte.to_ascii_lowercase()))
            }
            _ => {
                esc.reset();
                Some(Key::Unknown)
            }
        },
        EscState::Csi => {
            if let Some(key) = csi_final(byte) {
                esc.reset();
                return Some(key);
            }
            match byte {
                b'0'..=b'9' => {
                    esc.state = EscState::CsiParam(byte - b'0');
                    None
                }
                b';' => {
                    esc.state = EscState::CsiMod(1, 0);
                    None
                }
                0x20..=0x3f => {
                    esc.state = EscState::CsiSkip;
                    None
                }
                _ => {
                    esc.reset();
                    Some(Key::Unknown)
                }
            }
        }
        EscState::CsiParam(param) => match byte {
            b'~' => {
                esc.reset();
                Some(csi_tilde(param))
            }
            b'0'..=b'9' => {
                esc.state =
                    EscState::CsiParam(param.saturating_mul(10).saturating_add(byte - b'0'));
                None
            }
            b';' => {
                esc.state = EscState::CsiMod(param, 0);
                None
            }
            0x20..=0x3f => {
                esc.state = EscState::CsiSkip;
                None
            }
            _ => {
                esc.reset();
                Some(csi_final(byte).unwrap_or(Key::Unknown))
            }
        },
        EscState::CsiMod(param, modifier) => match byte {
            b'0'..=b'9' => {
                esc.state = EscState::CsiMod(
                    param,
                    modifier.saturating_mul(10).saturating_add(byte - b'0'),
                );
                None
            }
            b'~' => {
                esc.reset();
                Some(csi_tilde(param))
            }
            0x20..=0x3f => {
                esc.state = EscState::CsiSkip;
                None
            }
            _ => {
                esc.reset();
                let ctrl_or_alt = modifier == 5 || modifier == 3;
                Some(match (byte, ctrl_or_alt) {
                    (b'C', true) => Key::WordRight,
                    (b'D', true) => Key::WordLeft,
                    (b'H', true) => Key::BufferStart,
                    (b'F', true) => Key::BufferEnd,
                    _ => csi_final(byte).unwrap_or(Key::Unknown),
                })
            }
        },
        EscState::CsiSkip => {
            if (0x40..=0x7e).contains(&byte) {
                esc.reset();
                Some(Key::Unknown)
            } else {
                None
            }
        }
        EscState::Ss3 => {
            esc.reset();
            Some(csi_final(byte).unwrap_or(Key::Unknown))
        }
    }
}

/// Find an ANSI cursor-position report (`ESC [ <row> ; <col> R`, the reply to
/// `CSI 6n`) anywhere in `bytes`. Returns `(start, end, rows, cols)` where
/// `bytes[start..end]` is the report, so the caller can hand every OTHER byte
/// (keys typed while the query was in flight) back to the input path.
///
/// Used by the editor to measure the terminal (2026-11-03, operator report
/// "nano is not filling the entire UART screen"): a serial line has no
/// TIOCGWINSZ, so -- like `resize(1)` / busybox `ttysize` -- the CLI parks the
/// cursor at `CSI 999;999H`, asks for its position, and the terminal clamps
/// it to its real bottom-right corner. Zero or absurd values are rejected.
pub fn find_cursor_report(bytes: &[u8]) -> Option<(usize, usize, usize, usize)> {
    let mut start = 0usize;
    while start + 1 < bytes.len() {
        if bytes[start] == 0x1b && bytes[start + 1] == b'[' {
            if let Some(found) = parse_cursor_report_at(bytes, start) {
                return Some(found);
            }
        }
        start += 1;
    }
    None
}

fn parse_cursor_report_at(bytes: &[u8], start: usize) -> Option<(usize, usize, usize, usize)> {
    let mut i = start + 2;
    let mut fields = [0usize; 2];
    let mut field = 0usize;
    let mut digits = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'0'..=b'9' => {
                digits += 1;
                if digits > 5 {
                    return None;
                }
                fields[field] = fields[field] * 10 + usize::from(b - b'0');
            }
            b';' if field == 0 && digits > 0 => {
                field = 1;
                digits = 0;
            }
            b'R' if field == 1 && digits > 0 => {
                let (rows, cols) = (fields[0], fields[1]);
                if rows == 0 || cols == 0 || rows > 9999 || cols > 9999 {
                    return None;
                }
                return Some((start, i + 1, rows, cols));
            }
            _ => return None,
        }
        i += 1;
    }
    None
}

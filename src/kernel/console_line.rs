//! Pure leaf: console-output line assembly for the persistent console tee
//! (`console_log.rs`). No fs/uart/alloc dependencies so the logic is
//! host-testable (`tests/kernel_unit_tests.rs`), mirroring the `par_slot.rs` /
//! `kv_prefix_store.rs` pattern.
//!
//! Compliance: teeing console output into `/var/log/console.log` is part of
//! the LOG-001 comprehensive-audit-logging control (SOC 2 CC7.2/CC7.3,
//! ISO 27001 A.8.15, HIPAA §164.312(b), IEC 81001-5-1 5.4.6). The sensitive
//! token scan below is the single implementation — `logging.rs` delegates to
//! it so redaction semantics cannot drift between the two log paths.

/// Maximum bytes kept per assembled console line; longer output is split.
pub const TEE_LINE_CAP: usize = 192;

/// Incremental UTF-8-agnostic byte assembler: strips ANSI CSI escape
/// sequences and carriage returns, emits one completed line per `\n` (or a
/// forced flush when the line buffer fills).
///
/// Escape handling covers the sequences the CLI actually emits
/// (`ESC [ ... final-byte`); a lone ESC followed by a non-`[` byte is
/// dropped together with the ESC — the console never emits other escape
/// families (OSC/DCS) today.
pub struct LineAssembler {
    buf: [u8; TEE_LINE_CAP],
    len: usize,
    /// Length of the most recently completed line (valid after `feed`
    /// returns `Some`); `len` is already reset for the next line by then.
    last_len: usize,
    /// 0 = normal, 1 = ESC seen, 2 = inside CSI sequence.
    esc_state: u8,
}

impl LineAssembler {
    pub const fn new() -> Self {
        Self {
            buf: [0; TEE_LINE_CAP],
            len: 0,
            last_len: 0,
            esc_state: 0,
        }
    }

    /// Feed one byte. Returns `Some(len)` when a line completed; the line
    /// bytes are then available via [`Self::line`]. Trailing whitespace is
    /// trimmed; lines that are empty after trimming return `Some(0)`.
    pub fn feed(&mut self, b: u8) -> Option<usize> {
        match self.esc_state {
            1 => {
                // ESC seen: `[` opens a CSI sequence; anything else ends the
                // (unknown) escape and is dropped with it.
                self.esc_state = if b == b'[' { 2 } else { 0 };
                None
            }
            2 => {
                // CSI ends at a final byte in 0x40..=0x7E.
                if (0x40..=0x7e).contains(&b) {
                    self.esc_state = 0;
                }
                None
            }
            _ => match b {
                0x1b => {
                    self.esc_state = 1;
                    None
                }
                b'\r' => None,
                b'\n' => Some(self.take_line()),
                _ => {
                    if self.len == TEE_LINE_CAP {
                        // Buffer full: flush what we have as a line fragment
                        // so a never-newlined banner cannot wedge the tee.
                        return Some(self.take_line());
                    }
                    self.buf[self.len] = b;
                    self.len += 1;
                    None
                }
            },
        }
    }

    /// The most recently completed line (valid after `feed` returns Some).
    pub fn line(&self) -> &[u8] {
        &self.buf[..self.last_len]
    }

    fn take_line(&mut self) -> usize {
        let mut len = self.len;
        while len > 0 && (self.buf[len - 1] as char).is_ascii_whitespace() {
            len -= 1;
        }
        self.len = 0;
        self.last_len = len;
        len
    }
}

/// Notices-gate routing decision (2026-10-27, console-notices quiet-console
/// change): true → the status note is printed on the UART console (and
/// auto-teed from there); false → the caller uses the log-only
/// `console_log::tee_line` path so `/var/log/console.log` still carries the
/// line. Pure so the rule is host-testable; the `AtomicBool` plumbing and the
/// UART/tee fan-out live in `console_log.rs` (fs/uart dependencies keep that
/// module off the host test crates).
pub const fn status_note_to_console(notices_enabled: bool) -> bool {
    notices_enabled
}

/// Case-insensitive scan for credential-bearing tokens. Shared by
/// `logging.rs` (structured event fields) and `console_log.rs` (teed console
/// lines): a line/field containing any of these is replaced by a redaction
/// marker rather than persisted (HIPAA §164.312(b) — audit controls must not
/// themselves become a secret store).
pub fn contains_sensitive(bytes: &[u8]) -> bool {
    contains_token(bytes, b"password")
        || contains_token(bytes, b"passwd")
        || contains_token(bytes, b"secret")
        || contains_token(bytes, b"token")
        || contains_token(bytes, b"private_key")
        || wifi_join_with_password(bytes)
}

/// `wifi connect <name> <password>` standing anywhere in a line: since
/// 2026-12-30 the agent joins with a password (owner decision), and its plan
/// and step lines would carry it into the persisted console log.  A typed
/// line of the operator never reached the tee (the echo path is not hooked).
/// More than one word after the verb, flags apart, counts as a password; a
/// line that only names a network stays.
fn wifi_join_with_password(bytes: &[u8]) -> bool {
    // The command and the planner tool of the same name (`wifi_connect`).
    const VERB_LEN: usize = "wifi connect ".len();
    let Some(at) = bytes.windows(VERB_LEN).position(|w| {
        w.eq_ignore_ascii_case(b"wifi connect ") || w.eq_ignore_ascii_case(b"wifi_connect ")
    }) else {
        return false;
    };
    bytes[at + VERB_LEN..]
        .split(u8::is_ascii_whitespace)
        .filter(|t| !t.is_empty() && !t.starts_with(b"--"))
        .count()
        > 1
}

/// First word of `t` without a closing backtick or full stop.
fn first_word(t: &[u8]) -> &[u8] {
    let t = t.split(|b| *b == b' ').next().unwrap_or(t);
    let t = t.strip_suffix(b"`").unwrap_or(t);
    t.strip_suffix(b".").unwrap_or(t)
}

/// `wifi connect <name> <password>` in text that is about to be shown: the
/// same text with `****` for the password, or `None` when there is nothing
/// to hide.  Used by every UART output call, so a plan, a step line, a
/// question before a hold and captured step output never show it (owner,
/// 2026-12-30).  The command and the planner tool `wifi_connect`; a usage
/// text (`<ssid> <password>`) stays.  The password runs to the line's end.
pub fn mask_wifi_password(text: &[u8]) -> Option<alloc::vec::Vec<u8>> {
    const VERB_LEN: usize = "wifi connect ".len();
    let mut out: Option<alloc::vec::Vec<u8>> = None;
    let mut done = 0;
    let mut from = 0;
    while from + VERB_LEN <= text.len() {
        let Some(off) = text[from..].windows(VERB_LEN).position(|w| {
            w.eq_ignore_ascii_case(b"wifi connect ") || w.eq_ignore_ascii_case(b"wifi_connect ")
        }) else {
            break;
        };
        let quoted = from + off > 0 && text[from + off - 1] == b'`';
        let mut at = from + off + VERB_LEN;
        let end = text[at..]
            .iter()
            .position(|b| *b == b'\n' || *b == b'\r')
            .map_or(text.len(), |n| at + n);
        from = end;
        // Flags, then the name.
        let mut name = None;
        while at < end {
            while at < end && text[at] == b' ' {
                at += 1;
            }
            let stop = text[at..end]
                .iter()
                .position(|b| *b == b' ')
                .map_or(end, |n| at + n);
            let tok = &text[at..stop];
            at = stop;
            // The flags the command takes and its usage text shows, no others.
            if !matches!(tok, b"--wpa3" | b"--no-wait" | b"[--wpa3]" | b"[--no-wait]") {
                name = Some(tok);
                break;
            }
        }
        // A quoted command that ends with the name carries no password.
        // An exempted command is not the last word on its line: go on
        // looking right behind it.
        let Some(name) = name.filter(|n| !(n.is_empty() || quoted && n.contains(&b'`'))) else {
            from = at;
            continue;
        };
        while at < end && text[at] == b' ' {
            at += 1;
        }
        if at >= end {
            continue;
        }
        let rest = &text[at..end];
        // Only the exact words of a usage text stay; in doubt mask.
        let usage = matches!(name, b"<ssid>" | b"<name>")
            && matches!(first_word(rest), b"<password>" | b"[<password>]");
        if usage || rest == b"****" {
            from = at;
            continue;
        }
        let o = out.get_or_insert_with(alloc::vec::Vec::new);
        o.extend_from_slice(&text[done..at]);
        o.extend_from_slice(b"****");
        done = end;
    }
    out.map(|mut o| {
        o.extend_from_slice(&text[done..]);
        o
    })
}

/// Where the last `max` lines of `bytes` start.  A last line without its
/// line end counts as one.
pub fn tail_offset(bytes: &[u8], max: usize) -> usize {
    if max == 0 {
        return bytes.len();
    }
    let body = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    body.iter()
        .enumerate()
        .rev()
        .filter(|(_, &b)| b == b'\n')
        .nth(max - 1)
        .map_or(0, |(at, _)| at + 1)
}

fn contains_token(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }

    for start in 0..=haystack.len() - needle.len() {
        let mut matched = true;
        for i in 0..needle.len() {
            if haystack[start + i].to_ascii_lowercase() != needle[i] {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
    }
    false
}

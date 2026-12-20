//! Interaction log, capture level 3 — pure leaf (2026-12-09; UCF LOG-007,
//! owner decisions of that day: text capture is allowed on all channels,
//! retention is the vendor's setting, the text goes to the collector region
//! on vendor-designated storage, and a device with no working store keeps
//! serving requests, flagged, with its rows in a temporary log).
//!
//! WHAT THIS ADDS.  The metadata rows (`interaction_log.rs`) never hold
//! content.  At level 3 the content itself — a prompt, an answer, a console
//! line, an agent step — is written as TEXT RECORDS next to the rows, in the
//! collector region only.  A text record is SEALED on the device to the
//! vendor's public key (HPKE base mode, ML-KEM-768 / HKDF-SHA256 /
//! AES-128-GCM, one context per boot, one sequence number per part): the
//! device can write the text and can never read it back, the log file and
//! the `log io` readers never see it, and a stolen card yields ciphertext.
//! Only the holder of the vendor's private key reads it, off the device
//! (`tools/iolog_tool.py read`).  No key in the build = no text capture.
//!
//! Line forms (ASCII, one per line, in the same stream as the rows):
//!
//! ```text
//! txkey boot=<b> p=<i>/<n> d=<base64: part of the KEM ciphertext>
//! tx boot=<b> req=<r> ch=<channel> k=<kind> id=<n> len=<bytes> p=<i>/<n> c=<seq> d=<base64: sealed part>
//! ```
//!
//! Everything before ` d=` of a `tx` line is the part's associated data, so
//! a part cannot be moved to another record, request or boot.  Text lines
//! are outside the rows' hash chain (`Verifier` callers skip them with
//! [`is_text_line`]); a removed text record is found by its row, which
//! carries the byte count and CRC32 of the same text.
//!
//! Pure and host-tested (`tests/interaction_log_tests.rs`); the sealing
//! itself is the kernel's `hpke.rs`.

use core::fmt::Write;

/// Metadata rows only.
pub const LEVEL_METADATA: u8 = 1;
/// Rows plus sealed text records.
pub const LEVEL_TEXT: u8 = 3;

/// Text channels: what a `tx` line's `ch=` may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextChan {
    /// Prompts to and answers from a language model, local or remote.
    Model,
    /// Lines typed at the console or over SSH.
    Console,
    /// Agent plan steps and journal reasons.
    Agent,
}

impl TextChan {
    pub const ALL: [Self; 3] = [Self::Model, Self::Console, Self::Agent];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Console => "console",
            Self::Agent => "agent",
        }
    }

    const fn bit(self) -> u8 {
        match self {
            Self::Model => 1,
            Self::Console => 2,
            Self::Agent => 4,
        }
    }

    fn from_label(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.label() == s)
    }
}

const ALL_CHANNELS: u8 = 7;
/// Longest retention a setting may name (ten years).
pub const MAX_RETENTION_DAYS: u32 = 3_650;

/// The vendor's settings.  Saved as text (`/etc/agentic/iolog.conf`), with
/// build-time defaults; see [`Settings::parse`] for the form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub level: u8,
    channels: u8,
    /// Rows and text older than this are erased from the raw regions;
    /// 0 = no age limit (the oldest go when the ring wraps).
    pub retention_days: u32,
}

impl Settings {
    pub const DEFAULT: Self = Self {
        level: LEVEL_METADATA,
        channels: ALL_CHANNELS,
        retention_days: 0,
    };

    /// Does this configuration capture text on `chan`?
    pub const fn captures(self, chan: TextChan) -> bool {
        self.level >= LEVEL_TEXT && self.channels & chan.bit() != 0
    }

    pub fn set_level(&mut self, value: &str) -> Result<(), &'static str> {
        self.level = match value {
            "1" => LEVEL_METADATA,
            "3" => LEVEL_TEXT,
            _ => return Err("level is 1 (metadata) or 3 (metadata and sealed text)"),
        };
        Ok(())
    }

    /// `all`, or a comma list of channel names.
    pub fn set_channels(&mut self, value: &str) -> Result<(), &'static str> {
        if value == "all" {
            self.channels = ALL_CHANNELS;
            return Ok(());
        }
        let mut mask = 0u8;
        for name in value.split(',') {
            mask |= TextChan::from_label(name)
                .ok_or("channels: all, or a comma list of model, console, agent")?
                .bit();
        }
        self.channels = mask;
        Ok(())
    }

    pub fn set_retention(&mut self, value: &str) -> Result<(), &'static str> {
        match value.parse::<u32>() {
            Ok(days) if days <= MAX_RETENTION_DAYS => {
                self.retention_days = days;
                Ok(())
            }
            _ => Err("retention is a number of days, 0 (no age limit) to 3650"),
        }
    }

    fn set(&mut self, key: &str, value: &str) -> Result<(), &'static str> {
        match key {
            "level" => self.set_level(value),
            "channels" => self.set_channels(value),
            "retention_days" => self.set_retention(value),
            _ => Err("unknown setting"),
        }
    }

    /// `key=value` lines over `base`, closed by a line `end` — a file cut
    /// short is refused whole instead of being read as fewer settings.
    pub fn parse(text: &str, base: Self) -> Result<Self, &'static str> {
        let mut out = base;
        let mut ended = false;
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if ended {
                return Err("text after end");
            }
            if line == "end" {
                ended = true;
                continue;
            }
            let (key, value) = line.split_once('=').ok_or("not key=value")?;
            out.set(key, value)?;
        }
        if ended {
            Ok(out)
        } else {
            Err("no end line")
        }
    }

    pub fn write_channels(self, out: &mut impl Write) {
        if self.channels == ALL_CHANNELS {
            let _ = out.write_str("all");
            return;
        }
        let mut first = true;
        for c in TextChan::ALL {
            if self.channels & c.bit() != 0 {
                let _ = write!(out, "{}{}", if first { "" } else { "," }, c.label());
                first = false;
            }
        }
    }

    /// The saved form [`Settings::parse`] reads back.
    pub fn write(self, out: &mut impl Write) {
        let _ = writeln!(out, "level={}", self.level);
        let _ = out.write_str("channels=");
        self.write_channels(out);
        let _ = out.write_str("\n");
        let _ = writeln!(out, "retention_days={}", self.retention_days);
        let _ = out.write_str("end\n");
    }
}

/// Plain bytes per sealed part: with the 16-byte tag and base64 the line
/// stays under the ring reader's line limit.
pub const PART_PLAIN: usize = 288;
/// KEM ciphertext bytes per `txkey` line.
pub const KEY_PART: usize = 384;
/// One text record is cut at this many bytes (`len=` keeps the true size).
pub const TEXT_MAX: usize = 64 * 1024;

/// Parts a record of `len` text bytes is cut into (an empty text is one).
pub const fn parts_for(len: usize) -> usize {
    let kept = if len > TEXT_MAX { TEXT_MAX } else { len };
    if kept == 0 {
        1
    } else {
        kept.div_ceil(PART_PLAIN)
    }
}

/// Is `line` a text or key line (so not a row of the hash chain)?
pub fn is_text_line(line: &str) -> bool {
    line.starts_with("tx ") || line.starts_with("txkey ")
}

/// The associated data and first half of one `tx` line (everything before
/// ` d=`).  `kind` and the channel label are fixed words chosen by the
/// kernel, never text from outside.
#[allow(clippy::too_many_arguments)]
pub fn text_header(
    out: &mut impl Write,
    boot: u32,
    req: u32,
    chan: TextChan,
    kind: &str,
    id: u64,
    len: usize,
    part: usize,
    parts: usize,
    seq: u64,
) {
    let _ = write!(
        out,
        "tx boot={boot} req={req} ch={} k={kind} id={id} len={len} p={part}/{parts} c={seq}",
        chan.label()
    );
}

pub fn key_header(out: &mut impl Write, boot: u32, part: usize, parts: usize) {
    let _ = write!(out, "txkey boot={boot} p={part}/{parts}");
}

/// Standard base64 with padding.
pub fn base64(out: &mut impl Write, data: &[u8]) {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let c = |shift: u32| char::from(T[((n >> shift) & 63) as usize]);
        let _ = out.write_char(c(18));
        let _ = out.write_char(c(12));
        let _ = out.write_char(if chunk.len() > 1 { c(6) } else { '=' });
        let _ = out.write_char(if chunk.len() > 2 { c(0) } else { '=' });
    }
}

/// "No store works": the log file and every raw region refuse writes.  The
/// owner's rule (2026-12-09) is that the device keeps serving requests; the
/// state is FLAGGED and the rows wait in the temporary (in-memory) log.
#[derive(Clone, Copy, Debug, Default)]
pub struct StoreFlag {
    pub raised: bool,
    since_ms: u64,
    /// Times the flag was raised since boot.
    pub times: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlagEvent {
    Raised,
    /// A store took a write again after `held_ms` with none.
    Cleared {
        held_ms: u64,
    },
}

impl StoreFlag {
    pub const fn new() -> Self {
        Self {
            raised: false,
            since_ms: 0,
            times: 0,
        }
    }

    /// Feed the result of one flush: did ANY store take the rows?
    pub fn update(&mut self, any_store_ok: bool, now_ms: u64) -> Option<FlagEvent> {
        match (self.raised, any_store_ok) {
            (false, false) => {
                self.raised = true;
                self.since_ms = now_ms;
                self.times = self.times.saturating_add(1);
                Some(FlagEvent::Raised)
            }
            (true, true) => {
                self.raised = false;
                Some(FlagEvent::Cleared {
                    held_ms: now_ms.saturating_sub(self.since_ms),
                })
            }
            _ => None,
        }
    }
}

/// True when the text `parts` (joined) look like they carry a credential:
/// a `--by <user> <password> <code>` sign-in anywhere, or a line whose verb
/// always takes one (`user`, `usb`, `wifi configure|connect|enterprise`, `llm remote key`,
/// `cloud mount`, `group key`).  Level-3 capture drops such text whole
/// (security review 2026-12-09): the console dispatcher already withholds
/// these lines, but agent steps and journal reasons reach `text` by other
/// paths, and sealing a password to the vendor would hand it over.  A
/// second line of defence only: callers holding a command line apply the
/// console's full filter (`cli::should_store_history`) first.  Errs
/// toward dropping: a line that merely mentions `--by` is lost too.
pub fn carries_sign_in(parts: &[&[u8]]) -> bool {
    // No allocation (called on every capture): stream the bytes, keep the
    // last four for `--by` and the first three words in fixed buffers.
    let mut last = [0u8; 4];
    let mut words = [[0u8; 10]; 3];
    let mut lens = [0usize; 3];
    let mut word = 0usize;
    let mut in_word = false;
    for &b in parts.iter().flat_map(|p| p.iter()) {
        last = [last[1], last[2], last[3], b];
        if &last == b"--by" {
            return true;
        }
        if b.is_ascii_whitespace() {
            if in_word {
                word += 1;
                in_word = false;
            }
        } else if word < 3 {
            in_word = true;
            if lens[word] < 10 {
                words[word][lens[word]] = b;
            }
            lens[word] += 1;
        }
    }
    let w = |i: usize| -> &[u8] {
        if lens[i] <= 10 {
            &words[i][..lens[i]]
        } else {
            b""
        }
    };
    let (first, second, third) = (w(0), w(1), w(2));
    matches!(first, b"user" | b"usb")
        || (first == b"wifi" && matches!(second, b"configure" | b"connect" | b"enterprise"))
        || (first == b"llm" && second == b"remote" && third == b"key")
        || (first == b"cloud" && second == b"mount")
        || (first == b"group" && second == b"key")
}

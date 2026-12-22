//! Descriptive text layer `txt` of the real-time detection pipeline
//! (2026-12-09, M1 Task 9; spec addendum "txt descriptive text" in
//! docs/superpowers/specs/2026-12-09-realtime-4k-detection-design.md).
//!
//! Pure leaf (no kernel imports, host-tested in `tests/det_tests.rs`): the
//! published `Caption`, the text rules (printable ASCII only, whitespace
//! collapsed, cut at a word boundary to `TEXT_CAP` bytes), the rate rule and
//! the freshness limit, and the pluggable `CaptionBackend` the glue in
//! `det_svc` drives.
//!
//! No captioning MODEL exists in the tree yet.  The only backend is
//! `StubBackend`, TEST-ONLY: compiled only with `fault-injection` (never in a
//! shipped image) or in a host test crate.  It writes a deterministic short
//! sentence from frame statistics (mean brightness bucket, bright region yes
//! or no) and carries the marker word `stubcaption` so a test can prove the
//! text never reaches a log.  With no backend built, `tasks=...,txt` is
//! refused (`det_svc::OnError::NoCaptioner`).  A real model backend is a
//! follow-up.
//!
//! Freshness: a caption is withdrawn when older than
//! `stale_ms(every) = max(500 ms, 3 x every)` (age = now - capture time of
//! the frame it describes) - the text layer runs slower than detection, so
//! the detection limit (500 ms) alone would withdraw every caption at a slow
//! rate; three periods means "missed two runs in a row".
//!
//! Text from a model is NEVER logged: not in the audit chain, the
//! interaction log or the persisted console tee (the console shows only
//! seq / age / length; `detect caption` prints it with the untee'd
//! `Uart::write_echo`).

/// Published text capacity in bytes (ASCII).
pub const TEXT_CAP: usize = 240;
/// Raw backend output buffer (sanitized and cut down to `TEXT_CAP`).
pub const RAW_CAP: usize = 512;
/// Default and minimum caption period (`txtevery_ms=`).
pub const DEFAULT_EVERY_MS: u64 = 100;
pub const MIN_EVERY_MS: u64 = 100;
pub const MAX_EVERY_MS: u64 = 60_000;
/// The detection freshness limit; a caption's own limit is never shorter.
pub const BASE_STALE_MS: u64 = 500;

/// One published caption: the frame's `seq` and capture time, the text.
#[derive(Clone, Copy)]
pub struct Caption {
    pub seq: u64,
    pub t_ms: u64,
    pub text: [u8; TEXT_CAP],
    pub len: u8,
}

impl Caption {
    pub const fn empty() -> Caption {
        Caption {
            seq: 0,
            t_ms: 0,
            text: [0; TEXT_CAP],
            len: 0,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.text[..usize::from(self.len)]
    }

    /// Always valid: `sanitize_into` writes printable ASCII only.
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(self.as_bytes()).unwrap_or("")
    }
}

/// Freshness limit of a caption produced every `every_ms`.
pub fn stale_ms(every_ms: u64) -> u64 {
    BASE_STALE_MS.max(every_ms.saturating_mul(3))
}

/// A caption run is due `every_ms` after the previous run started.
pub fn due(now_ms: u64, last_run_ms: Option<u64>, every_ms: u64) -> bool {
    match last_run_ms {
        None => true,
        Some(t) => now_ms.saturating_sub(t) >= every_ms,
    }
}

/// Copy `raw` into `out.text`: printable ASCII only (anything else becomes a
/// space), runs of spaces collapsed, trimmed, and cut at the last word
/// boundary that fits `TEXT_CAP` (a single word longer than that is cut
/// hard).  False (and `out.len` 0) when nothing printable is left - an empty
/// caption is a failed run and is never published.
pub fn sanitize_into(raw: &[u8], out: &mut Caption) -> bool {
    let mut n = 0usize;
    let mut cut = false;
    let mut space = true; // drops leading spaces
    for &b in raw {
        let c = if (0x21..=0x7E).contains(&b) { b } else { b' ' };
        if c == b' ' {
            if space {
                continue;
            }
            space = true;
        } else {
            space = false;
        }
        if n == TEXT_CAP {
            cut = c != b' ';
            break;
        }
        out.text[n] = c;
        n += 1;
    }
    if cut && out.text[n - 1] != b' ' {
        // Mid-word: back up to the last space, if any.
        if let Some(sp) = out.text[..n].iter().rposition(|&c| c == b' ') {
            n = sp;
        }
    }
    while n > 0 && out.text[n - 1] == b' ' {
        n -= 1;
    }
    out.len = n as u8;
    n > 0
}

/// A captioning backend.  `xrgb` is the COARSE (whole-frame, letterboxed)
/// model input of the frame, `w` x `h` XRGB (B, G, R, X per pixel).  Writes
/// raw text into `out` and returns its length; Err = the run failed (never
/// published).
///
/// BLOCKING PRECONDITION for any real backend: `caption()` runs
/// synchronously inside the detection pump tick, so it MUST be bounded well
/// under `RUN_BUDGET_MS` (or time-sliced across calls).  A run that takes
/// longer latches the text layer off for the session (`run_once`), because
/// it would break the pump's tick budget and the detection cadence.
pub trait CaptionBackend {
    fn name(&self) -> &'static str;
    fn caption(
        &mut self,
        xrgb: &[u8],
        w: u32,
        h: u32,
        out: &mut [u8; RAW_CAP],
    ) -> Result<usize, ()>;
}

/// Longest a single caption run may take (ms) - the detection pump's tick
/// budget (`det_svc::TICK_BUDGET_MS`).
pub const RUN_BUDGET_MS: u64 = 15;

/// Outcome of one caption run.
#[derive(Debug, PartialEq, Eq)]
pub enum RunOutcome {
    /// Published-ready caption (seq / `t_ms` set by the caller).
    Ok,
    /// Backend error or empty text: nothing published.
    Failed,
    /// The run took longer than the budget: nothing published, and the
    /// caller must latch the text layer off.
    OverBudget,
}

/// One caption run, timed with `clock` (ms).  `out` is written only on
/// `RunOutcome::Ok`; `ms` receives the run time.  A run over `budget_ms` is
/// never published, even when its text is fine.
pub fn run_once(
    backend: &mut dyn CaptionBackend,
    xrgb: &[u8],
    w: u32,
    h: u32,
    raw: &mut [u8; RAW_CAP],
    fail: bool,
    budget_ms: u64,
    clock: &mut dyn FnMut() -> u64,
    out: &mut Caption,
    ms: &mut u64,
) -> RunOutcome {
    let t0 = clock();
    let res = if fail {
        Err(())
    } else {
        backend.caption(xrgb, w, h, raw)
    };
    *ms = clock().saturating_sub(t0);
    if *ms > budget_ms {
        return RunOutcome::OverBudget;
    }
    let mut cap = Caption::empty();
    match res {
        Ok(n) if sanitize_into(&raw[..n.min(RAW_CAP)], &mut cap) => {
            *out = cap;
            RunOutcome::Ok
        }
        _ => RunOutcome::Failed,
    }
}

/// TEST-ONLY deterministic backend (see the module note).
#[cfg(any(test, feature = "fault-injection"))]
pub struct StubBackend;

#[cfg(any(test, feature = "fault-injection"))]
impl CaptionBackend for StubBackend {
    fn name(&self) -> &'static str {
        "stub (test only)"
    }

    fn caption(
        &mut self,
        xrgb: &[u8],
        w: u32,
        h: u32,
        out: &mut [u8; RAW_CAP],
    ) -> Result<usize, ()> {
        let px = w as usize * h as usize;
        if px == 0 || xrgb.len() < px * 4 {
            return Err(());
        }
        let mut sum = 0u64;
        let mut bright = 0u64;
        for p in xrgb.chunks_exact(4).take(px) {
            let y = (u32::from(p[2]) * 77 + u32::from(p[1]) * 150 + u32::from(p[0]) * 29) >> 8;
            sum += u64::from(y);
            if y >= 0xE0 {
                bright += 1;
            }
        }
        let mean = sum / px as u64;
        let tone = match mean {
            0..=47 => "dark",
            48..=111 => "dim",
            112..=175 => "medium",
            _ => "bright",
        };
        // "A bright region" = at least 0.5 % of the input is near white.
        let region = if bright * 200 >= px as u64 {
            "with one bright region"
        } else {
            "with no bright region"
        };
        let parts: [&str; 5] = ["stubcaption: a ", tone, " picture ", region, "."];
        let mut n = 0;
        for s in parts {
            let b = s.as_bytes();
            out[n..n + b.len()].copy_from_slice(b);
            n += b.len();
        }
        Ok(n)
    }
}

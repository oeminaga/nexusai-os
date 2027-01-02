//! The detection log's rows and pace (2027-01-01, owner: "record the
//! detections in a separate dedicated logging"): pure, host-tested, `core`
//! only, no heap.  Glue: `det_log_svc.rs`.
//!
//! A log of its OWN (`/var/log/detect.log`), apart from the audit chain, the
//! console log and the interaction log, which never hold a box.  A row is
//! what the model reported for one frame: frame number, class numbers,
//! scores and boxes in source-frame pixels.  Never a picture, a class name,
//! a path or a person.  A detection aid's output, never a finding.
//!
//! Sampled, not complete: at most one row per `logevery_ms`, the newest
//! result then.  Three row kinds, one line each:
//!
//! ```text
//! S1 unix=<s|-> up_ms=<n> session=<n> source=<name> frame=<w>x<h> every_ms=<n> model=<8 hex>
//! D1 unix=<s|-> up_ms=<n> seq=<n> age_ms=<n> n=<k> boxes=<class>:<score x1000>:<x>,<y>,<w>,<h>;...
//! E1 unix=<s|-> up_ms=<n> session=<n> rows=<n> lost=<n>
//! ```
//!
//! `unix` is `-` while the clock is not set (never invented); `up_ms` is the
//! time since start-up; `boxes=-` = the model reported nothing in that frame.

use super::det_pipeline::Detections;
use core::fmt::{self, Write};

/// `logevery_ms=` range and default.
pub const MIN_EVERY_MS: u64 = 100;
pub const MAX_EVERY_MS: u64 = 60_000;
pub const DEFAULT_EVERY_MS: u64 = 1000;

/// Which published results become rows.
#[derive(Clone, Copy, Debug)]
pub struct Pace {
    every_ms: u64,
    last_ms: Option<u64>,
    last_seq: Option<u64>,
}

impl Pace {
    pub fn new(every_ms: u64) -> Self {
        Self {
            every_ms: every_ms.clamp(MIN_EVERY_MS, MAX_EVERY_MS),
            last_ms: None,
            last_seq: None,
        }
    }

    pub fn every_ms(&self) -> u64 {
        self.every_ms
    }

    /// True = write this result: a frame not written before, and the
    /// interval since the last row has passed.
    pub fn take(&mut self, now_ms: u64, seq: u64) -> bool {
        if self.last_seq == Some(seq) {
            return false;
        }
        if self
            .last_ms
            .is_some_and(|t| now_ms.saturating_sub(t) < self.every_ms)
        {
            return false;
        }
        self.last_ms = Some(now_ms);
        self.last_seq = Some(seq);
        true
    }
}

fn stamp(out: &mut dyn Write, kind: &str, unix: Option<u64>, up_ms: u64) -> fmt::Result {
    match unix {
        Some(s) => write!(out, "{kind} unix={s} up_ms={up_ms}"),
        None => write!(out, "{kind} unix=- up_ms={up_ms}"),
    }
}

/// `source` is one of the detector's own fixed names.
#[allow(clippy::too_many_arguments)]
pub fn start_row(
    out: &mut dyn Write,
    unix: Option<u64>,
    up_ms: u64,
    session: u64,
    source: &'static str,
    (w, h): (u32, u32),
    every_ms: u64,
    model: u32,
) -> fmt::Result {
    stamp(out, "S1", unix, up_ms)?;
    writeln!(
        out,
        " session={session} source={source} frame={w}x{h} every_ms={every_ms} model={model:08x}"
    )
}

pub fn row(out: &mut dyn Write, unix: Option<u64>, up_ms: u64, d: &Detections) -> fmt::Result {
    stamp(out, "D1", unix, up_ms)?;
    let n = d.n.min(d.boxes.len());
    write!(
        out,
        " seq={} age_ms={} n={n} boxes=",
        d.seq,
        up_ms.saturating_sub(d.t_ms)
    )?;
    if n == 0 {
        out.write_char('-')?;
    }
    for (i, b) in d.boxes[..n].iter().enumerate() {
        if i > 0 {
            out.write_char(';')?;
        }
        write!(
            out,
            "{}:{}:{},{},{},{}",
            b.class, b.score_x1000, b.x, b.y, b.w, b.h
        )?;
    }
    out.write_char('\n')
}

pub fn end_row(
    out: &mut dyn Write,
    unix: Option<u64>,
    up_ms: u64,
    session: u64,
    rows: u64,
    lost: u64,
) -> fmt::Result {
    stamp(out, "E1", unix, up_ms)?;
    writeln!(out, " session={session} rows={rows} lost={lost}")
}

#[cfg(test)]
mod tests {
    use super::super::det_pipeline::{Box, Detections};
    use super::*;

    #[test]
    fn pace_takes_a_new_frame_once_per_interval() {
        let mut p = Pace::new(1000);
        assert!(p.take(5000, 7));
        assert!(!p.take(5100, 7), "the same frame again");
        assert!(!p.take(5900, 8), "too soon");
        assert!(p.take(6000, 8));
        assert!(!p.take(9000, 8), "no new frame, however late");
        assert_eq!(Pace::new(1).every_ms(), MIN_EVERY_MS);
        assert_eq!(Pace::new(u64::MAX).every_ms(), MAX_EVERY_MS);
    }

    #[test]
    fn rows_are_one_line_each() {
        let mut s = String::new();
        start_row(&mut s, None, 10, 3, "view", (1920, 1080), 1000, 0xB8CE_0744).unwrap();
        assert_eq!(
            s,
            "S1 unix=- up_ms=10 session=3 source=view frame=1920x1080 every_ms=1000 model=b8ce0744\n"
        );
        let mut d = Detections::empty(41, 900);
        let mut s = String::new();
        row(&mut s, Some(1_800_000_000), 1000, &d).unwrap();
        assert_eq!(
            s,
            "D1 unix=1800000000 up_ms=1000 seq=41 age_ms=100 n=0 boxes=-\n"
        );
        d.n = 2;
        d.boxes[0] = Box {
            x: 1,
            y: 2,
            w: 30,
            h: 40,
            class: 2,
            score_x1000: 875,
        };
        d.boxes[1] = Box {
            x: 5,
            y: 6,
            w: 7,
            h: 8,
            class: 0,
            score_x1000: 300,
        };
        let mut s = String::new();
        row(&mut s, None, 1000, &d).unwrap();
        assert_eq!(
            s,
            "D1 unix=- up_ms=1000 seq=41 age_ms=100 n=2 boxes=2:875:1,2,30,40;0:300:5,6,7,8\n"
        );
        // A count past the array never reads past it.
        d.n = usize::MAX;
        let mut s = String::new();
        row(&mut s, None, 1000, &d).unwrap();
        assert_eq!(s.lines().count(), 1);
        let mut s = String::new();
        end_row(&mut s, None, 2000, 3, 12, 1).unwrap();
        assert_eq!(s, "E1 unix=- up_ms=2000 session=3 rows=12 lost=1\n");
    }
}

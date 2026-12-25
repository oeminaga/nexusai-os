//! Repeated refusals of a script as one audit row with a count (2026-12-24).
//!
//! WHY: a refused call costs a script nothing, and each one wrote an audit row.
//! The persisted trail keeps two files of 256 KiB, about 3 300 of these rows
//! each, so a loop over `records.ask` pushed the older file out within minutes.
//! Now a first refusal has a row of its own, equal ones that follow are counted,
//! and the count is written when the reason was not renewed for a minute, once a
//! minute while it goes on, and when the script ends.
//!
//! One entry is a user, a script and a reason.  What was refused (which app,
//! right and server) is only a hash: the first [`HASHES`] different ones of an
//! entry have a row each, any further one is counted, or a script that names
//! another server each time would write a row per call.  Reasons are few and one
//! script runs at a time, so the table has room for all; should it be full, the
//! oldest entry is written out and its place used again.
//!
//! The caller writes the row of a first refusal to the file at once.  A count
//! waits up to a minute in memory: a power cut loses it, never the first row.
//! Pure: the clock is passed in, and the rows go to the caller's function.

pub const SLOTS: usize = 32;
/// Different hashes of one entry that have a row each.
pub const HASHES: usize = 4;
pub const WINDOW_MS: u64 = 60_000;

/// The action the audit row has, also the one of the count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `AuditAction::MedStream`.
    Medical,
    /// `AuditAction::CapabilityDeny`.
    Capability,
}

#[derive(Clone, Copy, Debug)]
pub struct Refusal {
    pub user: u32,
    pub script: u32,
    pub kind: Kind,
    /// Row of a refusal, and of the count of equal ones after it.
    pub what: &'static str,
    pub again: &'static str,
    /// What was refused, e.g. which app and server.
    pub hash: u32,
}

impl Refusal {
    fn same(&self, o: &Self) -> bool {
        (self.user, self.script, self.kind, self.what) == (o.user, o.script, o.kind, o.what)
    }

    fn first(&self) -> Row {
        Row {
            user: self.user,
            kind: self.kind,
            what: self.what,
            first: true,
            n: self.hash,
        }
    }
}

/// One audit row.  `n` is the refusal's hash, or how many a count stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub user: u32,
    pub kind: Kind,
    pub what: &'static str,
    /// Of a first refusal, not a count: belongs in the file at once.
    pub first: bool,
    pub n: u32,
}

#[derive(Clone, Copy, Debug)]
struct Slot {
    refusal: Refusal,
    /// Hashes that have a row.
    seen: [Option<u32>; HASHES],
    /// Equal ones that no row stands for yet.
    more: u32,
    /// When the last row about it was written.
    at_ms: u64,
}

impl Slot {
    /// Writes the count, if there is one.
    fn count(&mut self, now_ms: u64, write: &mut impl FnMut(Row)) {
        if self.more > 0 {
            write(Row {
                user: self.refusal.user,
                kind: self.refusal.kind,
                what: self.refusal.again,
                first: false,
                n: self.more,
            });
            self.more = 0;
            self.at_ms = now_ms;
        }
    }
}

#[derive(Debug)]
pub struct Refusals([Option<Slot>; SLOTS]);

impl Default for Refusals {
    fn default() -> Self {
        Self::new()
    }
}

impl Refusals {
    #[must_use]
    pub const fn new() -> Self {
        Self([None; SLOTS])
    }

    /// One refusal.
    pub fn note(&mut self, r: Refusal, now_ms: u64, write: &mut impl FnMut(Row)) {
        self.tick(now_ms, write);
        if let Some(s) = self.0.iter_mut().flatten().find(|s| s.refusal.same(&r)) {
            let known = s.seen.contains(&Some(r.hash));
            match s.seen.iter_mut().find(|h| h.is_none()) {
                Some(free) if !known => {
                    *free = Some(r.hash);
                    write(r.first());
                }
                _ => {
                    s.more += 1;
                    if s.more == u32::MAX {
                        s.count(now_ms, write);
                    }
                }
            }
            return;
        }
        // A free place, else the oldest.
        let Some(place) = self
            .0
            .iter_mut()
            .min_by_key(|p| p.map_or((false, 0), |s| (true, s.at_ms)))
        else {
            return;
        };
        if let Some(old) = place {
            old.count(now_ms, write);
        }
        *place = Some(Slot {
            refusal: r,
            seen: core::array::from_fn(|i| (i == 0).then_some(r.hash)),
            more: 0,
            at_ms: now_ms,
        });
        write(r.first());
    }

    /// Writes the counts that are a minute old.
    pub fn tick(&mut self, now_ms: u64, write: &mut impl FnMut(Row)) {
        for place in &mut self.0 {
            match place {
                Some(s) if now_ms.saturating_sub(s.at_ms) < WINDOW_MS => {}
                Some(s) if s.more > 0 => s.count(now_ms, write),
                // Quiet for a minute: the next one is a first one again.
                _ => *place = None,
            }
        }
    }

    /// The script has ended: writes every count.
    pub fn end(&mut self, write: &mut impl FnMut(Row)) {
        for mut s in self.0.iter_mut().filter_map(Option::take) {
            s.count(0, write);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(hash: u32) -> Refusal {
        Refusal {
            user: 7,
            script: 52,
            kind: Kind::Medical,
            what: "off",
            again: "off-again",
            hash,
        }
    }

    fn row(what: &'static str, n: u32) -> Row {
        Row {
            user: 7,
            kind: Kind::Medical,
            what,
            first: !what.ends_with("-again"),
            n,
        }
    }

    /// How many refusals the rows stand for.
    fn stands_for(rows: &[Row]) -> u32 {
        rows.iter().map(|r| if r.first { 1 } else { r.n }).sum()
    }

    #[test]
    fn refusals_in_a_loop_are_two_rows() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        for i in 0..40 {
            r.note(refusal(5), i, &mut |x| rows.push(x));
            assert_eq!(rows, [row("off", 5)], "the first one at once");
        }
        r.end(&mut |x| rows.push(x));
        assert_eq!(rows, [row("off", 5), row("off-again", 39)]);
        r.end(&mut |x| rows.push(x));
        assert_eq!(rows.len(), 2, "counted once");
        r.note(refusal(5), 41, &mut |x| rows.push(x));
        assert_eq!(
            rows.last(),
            Some(&row("off", 5)),
            "the next run starts anew"
        );
    }

    #[test]
    fn single_refusal_has_no_count() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        r.note(refusal(5), 0, &mut |x| rows.push(x));
        r.tick(WINDOW_MS, &mut |x| rows.push(x));
        r.end(&mut |x| rows.push(x));
        assert_eq!(rows, [row("off", 5)]);
    }

    #[test]
    fn count_comes_after_a_minute_without_another_call() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        r.note(refusal(5), 10, &mut |x| rows.push(x));
        r.note(refusal(5), 11, &mut |x| rows.push(x));
        r.tick(10 + WINDOW_MS - 1, &mut |x| rows.push(x));
        assert_eq!(rows.len(), 1);
        r.tick(10 + WINDOW_MS, &mut |x| rows.push(x));
        assert_eq!(rows[1..], [row("off-again", 1)]);
        // Still going on: counted, no second first row.
        r.note(refusal(5), 20 + WINDOW_MS, &mut |x| rows.push(x));
        assert_eq!(rows.len(), 2);
        r.end(&mut |x| rows.push(x));
        assert_eq!(stands_for(&rows), 3);
    }

    #[test]
    fn another_user_script_reason_or_action_has_a_row_of_its_own() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        let a = refusal(1);
        for x in [
            a,
            Refusal { user: 8, ..a },
            Refusal { script: 53, ..a },
            Refusal { what: "right", ..a },
            Refusal {
                kind: Kind::Capability,
                ..a
            },
        ] {
            r.note(x, 0, &mut |x| rows.push(x));
        }
        assert_eq!(rows.len(), 5);
    }

    #[test]
    fn two_scripts_are_counted_apart() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        let (a, b) = (
            refusal(5),
            Refusal {
                script: 53,
                ..refusal(5)
            },
        );
        for x in [a, b, a, b, b] {
            r.note(x, 0, &mut |x| rows.push(x));
        }
        assert_eq!(rows, [row("off", 5), row("off", 5)]);
        r.end(&mut |x| rows.push(x));
        assert_eq!(rows[2..], [row("off-again", 1), row("off-again", 2)]);
    }

    #[test]
    fn first_servers_have_a_row_each() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        for hash in [0, 1, 0, 2, 3, 4, 5, 3, 4] {
            r.note(refusal(hash), 0, &mut |x| rows.push(x));
        }
        r.end(&mut |x| rows.push(x));
        let first = [0, 1, 2, 3].map(|h| row("off", h));
        assert_eq!(rows[..HASHES], first);
        assert_eq!(rows[HASHES..], [row("off-again", 5)]);
    }

    #[test]
    fn many_server_names_hide_neither_user_nor_reason() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        // Five minutes, each call with a name of its own.
        for i in 0..500_000 {
            r.note(
                refusal(i),
                u64::from(i) * 5 * WINDOW_MS / 500_000,
                &mut |x| {
                    rows.push(x);
                },
            );
        }
        r.end(&mut |x| rows.push(x));
        assert_eq!(rows[0], row("off", 0));
        assert!(rows[HASHES..]
            .iter()
            .all(|x| (x.user, x.what) == (7, "off-again")));
        assert_eq!(stands_for(&rows), 500_000);
        assert!(rows.len() <= HASHES + 5, "{} rows", rows.len());
    }

    #[test]
    fn capability_refusal_keeps_its_action_in_the_count() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        let a = Refusal {
            kind: Kind::Capability,
            ..refusal(5)
        };
        for _ in 0..40 {
            r.note(a, 0, &mut |x| rows.push(x));
        }
        r.end(&mut |x| rows.push(x));
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|x| x.kind == Kind::Capability));
        assert_eq!(rows[1].n, 39);
    }

    #[test]
    fn full_table_writes_the_oldest_out() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        let by = |user| Refusal { user, ..refusal(5) };
        for user in 0..SLOTS as u32 {
            r.note(by(user), u64::from(user), &mut |x| rows.push(x));
        }
        r.note(by(0), 40, &mut |x| rows.push(x));
        rows.clear();
        r.note(by(100), 50, &mut |x| rows.push(x));
        let users: Vec<_> = rows.iter().map(|x| (x.user, x.what, x.n)).collect();
        assert_eq!(users, [(0, "off-again", 1), (100, "off", 5)]);
    }

    #[test]
    fn clock_that_goes_back_loses_nothing() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        for now in [90_000, 10, 200_000, 0] {
            r.note(refusal(5), now, &mut |x| rows.push(x));
        }
        r.end(&mut |x| rows.push(x));
        assert_eq!(stands_for(&rows), 4);
    }
}

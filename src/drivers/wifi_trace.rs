// SPDX-License-Identifier: GPL-2.0-only
//! Wi-Fi join trace (2026-12-19): the last events of the station and the
//! radio in one time-ordered ring, printed by `wifi trace`.
//!
//! WHY: on the 5 Plus a join failed at a different step each time and the
//! counters of `wifi status` / `wifi hw` could not say which frame of which
//! step was sent, acknowledged or answered.  Each event is a fixed label
//! and up to three named numbers; no frame content, no key material, no
//! SSID - a trace can be pasted into a report.
//!
//! Pure leaf: no allocation, no I/O.  Writers are the station
//! (`wifi_sta`), the NIC wrapper (`wifi_net`) and the radio; they run on
//! one core, cooperatively.  The lock only keeps the host tests (threads)
//! sound: a writer that finds it taken drops its event.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

pub const CAP: usize = 160;

#[derive(Clone, Copy)]
pub struct Ev {
    /// Milliseconds (the net stack's clock, as given to `set_now`).
    pub t: u32,
    pub what: &'static str,
    pub detail: &'static str,
    /// Named numbers; an empty name ends the list.
    pub n: [(&'static str, u32); 3],
}

const NONE: Ev = Ev {
    t: 0,
    what: "",
    detail: "",
    n: [("", 0); 3],
};

struct Ring {
    ev: [Ev; CAP],
    head: usize,
    len: usize,
    lost: u32,
}

impl Ring {
    const fn new() -> Ring {
        Ring {
            ev: [NONE; CAP],
            head: 0,
            len: 0,
            lost: 0,
        }
    }
    fn push(&mut self, e: Ev) {
        let i = (self.head + self.len) % CAP;
        self.ev[i] = e;
        if self.len == CAP {
            self.head = (self.head + 1) % CAP;
            self.lost = self.lost.wrapping_add(1);
        } else {
            self.len += 1;
        }
    }
    fn for_each(&self, mut f: impl FnMut(&Ev)) -> u32 {
        for k in 0..self.len {
            f(&self.ev[(self.head + k) % CAP]);
        }
        self.lost
    }
}

static mut RING: Ring = Ring::new();
static BUSY: AtomicBool = AtomicBool::new(false);
static NOW: AtomicU32 = AtomicU32::new(0);

fn with<R>(f: impl FnOnce(&mut Ring) -> R) -> Option<R> {
    if BUSY.swap(true, Ordering::Acquire) {
        return None;
    }
    // Safety: BUSY admits one user at a time.
    let r = f(unsafe { &mut *core::ptr::addr_of_mut!(RING) });
    BUSY.store(false, Ordering::Release);
    Some(r)
}

/// The time later events are stamped with (called once per station poll).
pub fn set_now(ms: u64) {
    NOW.store(ms as u32, Ordering::Relaxed);
}

/// Record one event; the oldest is overwritten when the ring is full.
pub fn push(what: &'static str, detail: &'static str, n: [(&'static str, u32); 3]) {
    let t = NOW.load(Ordering::Relaxed);
    let _ = with(|r| r.push(Ev { t, what, detail, n }));
}

/// Shorthands for one, two and no numbers.
pub fn note(what: &'static str, detail: &'static str) {
    push(what, detail, [("", 0); 3]);
}
pub fn note1(what: &'static str, detail: &'static str, a: (&'static str, u32)) {
    push(what, detail, [a, ("", 0), ("", 0)]);
}
pub fn note2(
    what: &'static str,
    detail: &'static str,
    a: (&'static str, u32),
    b: (&'static str, u32),
) {
    push(what, detail, [a, b, ("", 0)]);
}

/// Forget everything.
pub fn clear() {
    let _ = with(|r| *r = Ring::new());
}

/// Oldest first; returns how many older events were overwritten.
pub fn for_each(f: impl FnMut(&Ev)) -> u32 {
    with(|r| r.for_each(f)).unwrap_or(0)
}

/// One event as a line: `<ms since first> <what> <detail> name=value ...`.
pub fn line(e: &Ev, t0: u32, w: &mut dyn core::fmt::Write) -> core::fmt::Result {
    write!(w, "{:>7} ms  {}", e.t.wrapping_sub(t0), e.what)?;
    if !e.detail.is_empty() {
        write!(w, " {}", e.detail)?;
    }
    for (k, v) in e.n {
        if k.is_empty() {
            break;
        }
        write!(w, " {}={}", k, v)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // On a ring of its own: the shared one is written by every station
    // test of the crate, on other threads.
    #[test]
    fn ring_keeps_the_newest_in_order() {
        let mut r = Ring::new();
        for i in 0..(CAP as u32 + 5) {
            r.push(Ev {
                t: 1000 + i,
                what: "tx",
                detail: "auth",
                n: [("n", i), ("", 0), ("", 0)],
            });
        }
        let mut seen = Vec::new();
        let lost = r.for_each(|e| seen.push(*e));
        assert_eq!(seen.len(), CAP);
        assert_eq!(
            (seen[0].n[0].1, seen[CAP - 1].n[0].1, lost),
            (5, CAP as u32 + 4, 5)
        );
        let mut s = String::new();
        line(&seen[0], 1000, &mut s).unwrap();
        assert_eq!(s, "      5 ms  tx auth n=5");
    }
}

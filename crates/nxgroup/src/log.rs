//! The group log: a ring of the newest `LOG_CAP` entries.  The kernel keeps
//! the whole log in a file; this ring only has to hold every entry that is
//! not committed yet, which `propose` guarantees.
//!
//! An index older than the ring is committed (uncommitted entries always
//! fit), and committed entries are the same on every member, so such an
//! index is treated as matching without looking.

use crate::{Entry, LOG_CAP};

pub(crate) struct Log {
    ring: [Option<Entry>; LOG_CAP],
    pub last_index: u64,
    pub last_term: u64,
    pub commit: u64,
}

impl Log {
    pub const fn new() -> Self {
        Self {
            ring: [None; LOG_CAP],
            last_index: 0,
            last_term: 0,
            commit: 0,
        }
    }

    pub fn get(&self, index: u64) -> Option<&Entry> {
        if index == 0 || index > self.last_index || self.last_index - index >= LOG_CAP as u64 {
            return None;
        }
        self.ring[(index % LOG_CAP as u64) as usize]
            .as_ref()
            .filter(|e| e.index == index)
    }

    /// `None` = older than the ring.
    pub fn term_at(&self, index: u64) -> Option<u64> {
        if index == 0 {
            Some(0)
        } else {
            self.get(index).map(|e| e.term)
        }
    }

    pub fn push(&mut self, e: Entry) {
        self.ring[(e.index % LOG_CAP as u64) as usize] = Some(e);
        self.last_index = e.index;
        self.last_term = e.term;
    }

    /// Drop everything after `to`.  The caller has checked `to >= commit`
    /// and that `to` is inside the ring (or 0).
    pub fn truncate(&mut self, to: u64, to_term: u64) {
        let mut i = to + 1;
        while i <= self.last_index {
            if self.last_index - i < LOG_CAP as u64 {
                self.ring[(i % LOG_CAP as u64) as usize] = None;
            }
            i += 1;
        }
        self.last_index = to;
        self.last_term = to_term;
    }
}

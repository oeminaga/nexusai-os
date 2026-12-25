//! The refusals of a running script as audit rows (2026-12-24, UCF SBX-001).
//!
//! Every refused call of a script comes here (`sandbox::check_or_audit`, the file
//! functions of `python.rs`, `med_chan_svc`, `med_app_svc`): the first ones of a
//! user, script and reason have a row each, further ones become a count
//! (`refusals`).  Allowed actions never come here.
//!
//! No heap, and no row is written with the lock of the table held.  Queues only:
//! who may write the file at that point does so.

use super::audit::{audit_log, AuditAction, AuditResult};
use super::refusals::{again, Refusal, Refusals, Row, ROWS};
use super::sandbox;
use super::wallclock::monotonic_ms;
use spin::Mutex;

static TABLE: Mutex<Refusals<AuditAction>> = Mutex::new(Refusals::new());

fn row(r: Row<AuditAction>) {
    audit_log(r.user, r.action, r.what, AuditResult::Denied, r.n);
}

/// A refused call of the running script.  `hash` = what was refused, as the row
/// has it.  A name `refusals::again` does not know gets a row each time.
pub fn refused(user: u32, action: AuditAction, what: &'static str, hash: u32) {
    let Some(again) = again(what) else {
        return audit_log(user, action, what, AuditResult::Denied, hash);
    };
    note(Refusal {
        user,
        script: sandbox::current_script(),
        action,
        what,
        again,
        hash,
    });
}

/// The same with a name of its own for the count.  True: a first refusal, its
/// row is in the queue.
pub fn note(r: Refusal<AuditAction>) -> bool {
    let mut rows = [None; ROWS];
    let mut free = rows.iter_mut();
    let mut table = TABLE.lock();
    table.note(r, monotonic_ms(), &mut |x| {
        if let Some(place) = free.next() {
            *place = Some(x);
        }
    });
    drop(table);
    rows.into_iter().flatten().for_each(row);
    rows.iter().flatten().any(|r| r.first)
}

/// From the service pump: writes counts that are a minute old.
pub fn tick() {
    loop {
        let Some(mut table) = TABLE.try_lock() else {
            return;
        };
        let next = table.due(monotonic_ms());
        drop(table);
        let Some(r) = next else {
            return;
        };
        row(r);
    }
}

/// A script has ended: writes every count.
pub fn end() {
    loop {
        let mut table = TABLE.lock();
        let next = table.end();
        drop(table);
        let Some(r) = next else {
            return;
        };
        row(r);
    }
}

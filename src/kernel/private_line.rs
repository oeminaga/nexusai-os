//! Is the console working on a line that names a patient (pure leaf,
//! 2026-12-24)?
//!
//! `cli.rs` sets the flag for the length of such a line, and every way out of
//! the device asks it: a local inference, a remote model, an HTTPS request, the
//! console log.  A command that forgets to ask is stopped there all the same.
//! Only the patient turn passes: it has its own calls (`infer_private`,
//! `https_request_to_peer`).

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

static ON: AtomicBool = AtomicBool::new(false);
static REFUSED: AtomicBool = AtomicBool::new(false);
/// It is on for a plan with a private step only: its other steps are ordinary.
static PLAN_ONLY: AtomicBool = AtomicBool::new(false);
/// The kernel is writing a notice of its own to the log.
static OWN_NOTICE: AtomicBool = AtomicBool::new(false);
/// The kernel is making a request of its own.
static OWN_REQUEST: AtomicBool = AtomicBool::new(false);
/// Lines the console log did not get, and whether bytes without a line end
/// were among them.
static WITHHELD: AtomicU32 = AtomicU32::new(0);
static WITHHELD_ANY: AtomicBool = AtomicBool::new(false);
static SAID_LONG: AtomicBool = AtomicBool::new(false);

/// Stands in the console log for what was withheld: the gap is no fault of
/// the log.  Fixed text, nothing of the line.
pub const WITHHELD_NOTE: &str = "console output withheld: a line about a patient";
/// An app may run for hours: from this many lines on the log says it at once.
const LONG: u32 = 20;

/// Stands where a capture around a plan would have a private step's output.
pub const STEP_WITHHELD: &str = "(output withheld: a step about a patient)";

/// What the operator is told, wherever such a line was stopped.
pub const REFUSAL: &str = "console: not given to a model or to the network - this line names a patient; ask at the local console: medical ask <question, with patient=<id> or the name and the birth date>";

/// Until this is dropped the line is worked on.
#[must_use]
pub struct Scope {
    outer: bool,
    plan_only: bool,
    /// What a notice or a request of the kernel had set when the line began.
    own: (bool, bool),
}

/// A line within a private one is private too, whatever it says.  What a
/// request or notice of the kernel had set is for that alone: while a request
/// waits, a line can run (also over SSH), and gets nothing of it.
pub fn enter(private: bool) -> Scope {
    let outer = ON.load(Relaxed);
    let own = (OWN_NOTICE.load(Relaxed), OWN_REQUEST.load(Relaxed));
    if !outer {
        reset();
        ON.store(private, Relaxed);
    }
    let plan_only = PLAN_ONLY.load(Relaxed);
    if private {
        PLAN_ONLY.store(false, Relaxed);
    }
    OWN_NOTICE.store(false, Relaxed);
    OWN_REQUEST.store(false, Relaxed);
    Scope {
        outer,
        plan_only,
        own,
    }
}

/// For a plan, `private` = one of its steps is: nothing it prints goes to the
/// log and nothing leaves the device until this is dropped, but its other
/// steps keep their commands and outputs ([`line_active`]).
pub fn enter_plan(private: bool) -> Scope {
    let only = private && (!active() || PLAN_ONLY.load(Relaxed));
    let scope = enter(private);
    PLAN_ONLY.store(only || scope.plan_only, Relaxed);
    scope
}

impl Scope {
    /// Something was refused, and nobody has said so yet.
    #[must_use]
    pub fn untold(&self) -> bool {
        !self.outer && REFUSED.swap(false, Relaxed)
    }

    /// How many lines the console log did not get; to be said once, at the
    /// end of the outermost line.
    #[must_use]
    pub fn withheld(&self) -> u32 {
        if self.outer || !WITHHELD_ANY.swap(false, Relaxed) {
            return 0;
        }
        WITHHELD.swap(0, Relaxed).max(1)
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        ON.store(self.outer, Relaxed);
        PLAN_ONLY.store(self.plan_only, Relaxed);
        OWN_NOTICE.store(self.own.0, Relaxed);
        OWN_REQUEST.store(self.own.1, Relaxed);
    }
}

#[must_use]
pub fn active() -> bool {
    ON.load(Relaxed)
}

/// The line or step itself is private, not just the plan around it.
#[must_use]
pub fn line_active() -> bool {
    active() && !PLAN_ONLY.load(Relaxed)
}

/// For the main loop, where no command runs (2026-12-24).  A script that is
/// ended by a jump out of the interpreter drops nothing, and a flag that stays
/// would keep every later line from the models and from the log.
pub fn reset() {
    ON.store(false, Relaxed);
    PLAN_ONLY.store(false, Relaxed);
    REFUSED.store(false, Relaxed);
    OWN_NOTICE.store(false, Relaxed);
    OWN_REQUEST.store(false, Relaxed);
    WITHHELD.store(0, Relaxed);
    WITHHELD_ANY.store(false, Relaxed);
    SAID_LONG.store(false, Relaxed);
}

/// For the console log: `true` = these bytes stay out, they may repeat the
/// line.
#[must_use]
pub fn withhold(bytes: &[u8]) -> bool {
    if !active() || OWN_NOTICE.load(Relaxed) || bytes.is_empty() {
        return false;
    }
    let ends = bytes.split(|&b| b == b'\n').count() - 1;
    WITHHELD.fetch_add(u32::try_from(ends).unwrap_or(u32::MAX), Relaxed);
    WITHHELD_ANY.store(true, Relaxed);
    true
}

/// Once in a line that goes on for long.
#[must_use]
pub fn long() -> bool {
    active() && WITHHELD.load(Relaxed) >= LONG && !SAID_LONG.swap(true, Relaxed)
}

/// Heap pressure, USB, certificates, drivers: the kernel says it, not the
/// line, and with the console notices off the log is its only place.
pub fn own_notice<R>(f: impl FnOnce() -> R) -> R {
    during(&OWN_NOTICE, f)
}

/// A request of the kernel that began while the line was worked on
/// (certificate check-in): nothing of the line is in it.  Only for a request
/// whose address and content are fixed before any line is typed.
pub fn own_request<R>(f: impl FnOnce() -> R) -> R {
    during(&OWN_REQUEST, f)
}

fn during<R>(flag: &AtomicBool, f: impl FnOnce() -> R) -> R {
    let was = flag.swap(true, Relaxed);
    let r = f();
    flag.store(was, Relaxed);
    r
}

/// A name or path in a notice of the kernel: the operator chose it, perhaps
/// after the patient.
#[must_use]
pub fn shown(name: &str) -> &str {
    shown_if(active(), name)
}

/// The same for a job that goes on after its line: `private` = [`active`] when
/// it was started (2026-12-24).
#[must_use]
pub fn shown_if(private: bool, name: &str) -> &str {
    if private {
        "(name withheld)"
    } else {
        name
    }
}

/// For a way out of the device: `true` = not with this line.
#[must_use]
pub fn refuse() -> bool {
    let on = active() && !OWN_REQUEST.load(Relaxed);
    if on {
        REFUSED.store(true, Relaxed);
    }
    on
}

/// The operator has read [`REFUSAL`].
pub fn told() {
    REFUSED.store(false, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test: the flag is one for the device.
    #[test]
    fn a_private_line_stays_private_to_its_end() {
        assert!(!active() && !refuse());
        {
            let plain = enter(false);
            assert!(!refuse() && !plain.untold());
        }
        let line = enter(true);
        {
            let step = enter(false);
            assert!(active(), "a step of the line");
            assert!(refuse());
            assert!(!step.untold(), "the line says it, once");
        }
        assert!(active());
        assert!(line.untold() && !line.untold());
        assert!(refuse());
        told();
        assert!(!line.untold());
        drop(line);
        assert!(!active());

        // The log: what the line prints stays out and is counted, what the
        // kernel says stands in it.
        assert!(!withhold(b"plain\n"));
        let line = enter(true);
        assert_eq!(line.withheld(), 0);
        assert!(withhold(b"Miller") && withhold(b"\n") && withhold(b"a\nb\n"));
        assert!(!own_notice(|| withhold(b"heap pressure\n")));
        assert!(withhold(b"c\n") && !long());
        {
            let step = enter(false);
            assert!(withhold(b"d\n"));
            assert_eq!(step.withheld(), 0, "the line says it, once");
        }
        assert_eq!((line.withheld(), line.withheld()), (5, 0));
        assert!(withhold(b"no line end"));
        assert_eq!(line.withheld(), 1);
        assert!(withhold(&[b'\n'; 20]) && long() && !long());
        assert_eq!(shown("/rec/miller.mp4"), "(name withheld)");

        // The kernel's own request passes and is no refusal of the line.
        assert!(!own_request(refuse) && !line.untold());
        assert!(refuse() && line.untold());

        // A line typed while such a request waits is not covered by it.
        drop(line);
        let line = own_request(|| {
            let line = enter(true);
            assert!(refuse());
            line
        });
        assert!(line.untold());
        drop(line);

        // Such a request or notice within a private line, and a line that
        // runs while it waits (an SSH command): not covered by it, and the
        // request goes on as it was.
        let line = enter(true);
        own_request(|| {
            assert!(!refuse());
            {
                let nested = enter(false);
                assert!(refuse() && !nested.untold());
            }
            assert!(!refuse(), "the kernel's request goes on");
        });
        own_notice(|| {
            {
                let _nested = enter(true);
                assert!(withhold(b"Miller\n"));
            }
            assert!(!withhold(b"heap pressure\n"));
        });
        assert!(line.untold());

        // Never dropped, as after a jump out of a script.
        core::mem::forget(line);
        assert!(active());
        reset();
        assert!(!active() && !refuse() && !withhold(b"x\n"));
        assert_eq!(shown("a"), "a");
        assert_eq!(shown_if(true, "a"), "(name withheld)");
        let next = enter(true);
        assert_eq!(next.withheld(), 0);
        drop(next);

        // A plan with one private step: all of it stays out of the log and
        // away from the network, and only that step counts as private itself.
        let plan = enter_plan(true);
        assert!(active() && !line_active() && refuse() && withhold(b"note\n"));
        {
            let _step = enter(true);
            assert!(line_active());
        }
        {
            let _step = enter(false);
            assert!(active() && !line_active());
        }
        assert!(active() && !line_active());
        assert_eq!(plan.withheld(), 1);
        drop(plan);
        assert!(!active());
        drop(enter_plan(false));
        // In a private line a plan is no less private.
        let line = enter(true);
        for private in [false, true] {
            let _plan = enter_plan(private);
            assert!(line_active());
        }
        assert!(line_active());
        drop(line);
        core::mem::forget(enter_plan(true));
        reset();
        assert!(!active() && !PLAN_ONLY.load(Relaxed));
    }
}

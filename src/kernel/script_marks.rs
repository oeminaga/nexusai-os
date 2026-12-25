//! Whose is it, a script's or the operator's?  The bookkeeping behind the
//! interpreter reset (`python.rs drop_script_state`) for things both can
//! change: Bluetooth links, the open camera, the USB camera choice, the
//! desktop theme.  And why a
//! reset failed, in words for the operator.
//!
//! A pure leaf since 2026-12-24 (app medical access, review round 2): each of
//! the three first had a rule of its own next to the driver, untested, and
//! each could take something from the operator - a link in a reused slot, the
//! camera `detect app` runs on, the theme chosen on the desktop.  Host tests
//! are mounted by `tests/real_modules.rs`.

use alloc::string::String;
use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

/// Which connection numbers are links a script made (bit = number).
///
/// Numbers are reused, so a mark lives no longer than its link: the driver
/// reports every begin and every end, whoever caused them.
pub struct LinkMarks {
    open: AtomicU32,
    /// Slots whose last link was a script's, also after it ended: what the
    /// device sent (notes, GATT results) waits there until a reset.
    traces: AtomicU32,
    /// The connection attempt on its way is a script's.  It can come up long
    /// after the script was told it did not.
    attempt: AtomicBool,
}

impl LinkMarks {
    pub const fn new() -> Self {
        Self {
            open: AtomicU32::new(0),
            traces: AtomicU32::new(0),
            attempt: AtomicBool::new(false),
        }
    }

    /// A connection attempt is on its way (there is one at a time).
    pub fn attempt(&self, by_script: bool) {
        self.attempt.store(by_script, Ordering::Release);
    }

    /// It ended without a link.
    pub fn attempt_over(&self) {
        self.attempt.store(false, Ordering::Release);
    }

    pub fn attempt_is_script(&self) -> bool {
        self.attempt.load(Ordering::Acquire)
    }

    /// A link began in this slot: it belongs to whoever attempted it.
    pub fn began(&self, conn: u8) {
        let bit = Self::bit(conn);
        for m in [&self.open, &self.traces] {
            m.fetch_and(!bit, Ordering::AcqRel);
        }
        if self.attempt.swap(false, Ordering::AcqRel) {
            for m in [&self.open, &self.traces] {
                m.fetch_or(bit, Ordering::AcqRel);
            }
        }
    }

    /// The link in this slot ended.
    pub fn ended(&self, conn: u8) {
        self.open.fetch_and(!Self::bit(conn), Ordering::AcqRel);
    }

    /// The stack dropped every link, attempt and result at once.
    pub fn all_gone(&self) {
        self.open.store(0, Ordering::Release);
        self.traces.store(0, Ordering::Release);
        self.attempt_over();
    }

    pub fn is_script(&self, conn: u8) -> bool {
        self.open.load(Ordering::Acquire) & Self::bit(conn) != 0
    }

    /// Close every link a script made.  `close` says whether the link is
    /// gone; one that is not keeps its mark, so that the next reset tries
    /// again, and the first such number is the error.
    pub fn close_all(&self, mut close: impl FnMut(u8) -> bool) -> Result<(), u8> {
        let mut left = Ok(());
        for c in 0..32 {
            // Read per link: another one can end while the first is closed.
            if !self.is_script(c) {
                continue;
            }
            if close(c) {
                self.ended(c);
            } else if left.is_ok() {
                left = Err(c);
            }
        }
        left
    }

    /// Clear what ended links of scripts left in their slots.  `clear` says
    /// whether it could; if not, the next reset tries again (`false`).
    pub fn drop_traces(&self, mut clear: impl FnMut(u8) -> bool) -> bool {
        let mut all_gone = true;
        for c in 0..32 {
            let bit = Self::bit(c);
            if self.is_script(c) || self.traces.load(Ordering::Acquire) & bit == 0 {
                continue;
            }
            if clear(c) {
                self.traces.fetch_and(!bit, Ordering::AcqRel);
            } else {
                all_gone = false;
            }
        }
        all_gone
    }

    fn bit(conn: u8) -> u32 {
        1u32.checked_shl(u32::from(conn)).unwrap_or(0)
    }
}

#[derive(Clone, Copy)]
enum Held<T> {
    Operators,
    /// A script changed it.  `before` = the operator's open camera, if any.
    Script {
        before: Option<T>,
    },
}

/// Whose the camera is, and what the operator had open before a script
/// changed it.  `T` = the settings needed to open it again.  Nothing a script
/// chose (source, size, rate) survives the reset.
pub struct CameraOwner<T>(spin::Mutex<Held<T>>);

impl<T: Copy + PartialEq> CameraOwner<T> {
    pub const fn new() -> Self {
        Self(spin::Mutex::new(Held::Operators))
    }

    /// The operator opened, closed or took over the camera as it is now.
    pub fn operators(&self) {
        *self.0.lock() = Held::Operators;
    }

    /// Run a script's open or close.  `now` = the settings of the open
    /// camera.  Compared before and after instead of trusting the result: a
    /// refused open can leave the camera changed, or untouched.
    pub fn by_script<R>(&self, now: impl Fn() -> Option<T>, act: impl FnOnce() -> R) -> R {
        let held = *self.0.lock();
        let before = match held {
            Held::Operators => now(),
            Held::Script { before } => before,
        };
        // Reports `operators()` like any open: not under the lock.
        let r = act();
        *self.0.lock() = if now() == before {
            Held::Operators
        } else {
            Held::Script { before }
        };
        r
    }

    /// Give the camera back: the operator's is opened again with its own
    /// settings; without one, or when that fails, the camera is closed.
    /// `false` = the operator had a camera open and has none now: the caller
    /// must say so.
    #[must_use]
    pub fn undo_script(&self, reopen: impl FnOnce(T) -> bool, close: impl FnOnce()) -> bool {
        let held = core::mem::replace(&mut *self.0.lock(), Held::Operators);
        let Held::Script { before } = held else {
            return true;
        };
        let back = before.is_some_and(reopen);
        if !back {
            close();
        }
        self.operators();
        back || before.is_none()
    }
}

/// A choice (an index) scripts can change for their own time only.
pub struct Choice {
    now: AtomicUsize,
    /// The operator's while a script's is in force, else `NONE`.
    before: AtomicUsize,
}

impl Choice {
    const NONE: usize = usize::MAX;

    pub const fn new(at_boot: usize) -> Self {
        Self {
            now: AtomicUsize::new(at_boot),
            before: AtomicUsize::new(Self::NONE),
        }
    }

    pub fn get(&self) -> usize {
        self.now.load(Ordering::Relaxed)
    }

    /// The operator's word: it stays, whatever a script had set.
    pub fn set(&self, v: usize) {
        self.before.store(Self::NONE, Ordering::Relaxed);
        self.now.store(v, Ordering::Relaxed);
    }

    pub fn set_by_script(&self, v: usize) {
        if self.before.load(Ordering::Relaxed) == Self::NONE {
            self.before.store(self.get(), Ordering::Relaxed);
        }
        self.now.store(v, Ordering::Relaxed);
    }

    /// The operator goes on with what is in force, also when a script had
    /// set it.
    pub fn keep(&self) {
        self.before.store(Self::NONE, Ordering::Relaxed);
    }

    /// Interpreter reset: the operator's choice comes back.
    pub fn forget_script(&self) {
        let before = self.before.swap(Self::NONE, Ordering::Relaxed);
        if before != Self::NONE {
            self.now.store(before, Ordering::Relaxed);
        }
    }
}

/// Why the interpreter could not be made fresh, with the way out: an app that
/// needs a fresh one does not start, and the operator must learn what to do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ResetProblem {
    /// This build has no `MicroPython`.
    NotBuilt,
    ScriptRunning,
    NoInterpreter,
    /// A worker core still paints a script's drawing.
    Drawing,
    /// Core 1 still renders a script's video stream.
    Video,
    /// This Bluetooth link of a script is still open.
    Link(u8),
    /// A script's Bluetooth connection attempt is still on its way.
    LinkAttempt,
    BluetoothBusy,
}

impl fmt::Display for ResetProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotBuilt => f.write_str("python: this build has no MicroPython; use an image that has it"),
            Self::ScriptRunning => f.write_str("python: a script is still running; wait for it or stop it with Ctrl-C, then try again"),
            Self::NoInterpreter => f.write_str("python: the interpreter did not start again; free memory (llm unload) and try again, or type reboot"),
            Self::Drawing => f.write_str("gui: another core still paints an earlier script's drawing; try again in a few seconds, or type reboot"),
            Self::Video => f.write_str("video: another core still works on an earlier script's stream; try again in a few seconds, or type reboot"),
            Self::Link(c) => write!(f, "bt: connection {c} made by a script did not close; type bt disconnect {c}, or bt off then bt on"),
            Self::LinkAttempt => f.write_str("bt: a script's connection attempt did not end; try again, or type bt off then bt on"),
            Self::BluetoothBusy => f.write_str("bt: Bluetooth is busy with another request; try again"),
        }
    }
}

/// All problems of one reset in one line; `None` = there was none.
pub fn problem_text(problems: &[ResetProblem]) -> Option<String> {
    let mut out = String::new();
    for p in problems {
        if !out.is_empty() {
            out.push_str(" | ");
        }
        let _ = fmt::Write::write_fmt(&mut out, format_args!("{p}"));
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;

    fn script_link(m: &LinkMarks, c: u8) {
        m.attempt(true);
        m.began(c);
    }

    #[test]
    fn a_link_in_a_reused_slot_is_not_the_scripts() {
        // The script's link is dropped by the peer (or closed by the
        // operator), then the operator connects and gets the same number.
        let m = LinkMarks::new();
        script_link(&m, 0);
        assert!(m.is_script(0));
        m.ended(0);
        assert!(!m.is_script(0));
        m.attempt(false);
        m.began(0);
        assert_eq!(
            m.close_all(|_| panic!("closed the operator's link")),
            Ok(())
        );
        assert!(m.drop_traces(|_| panic!("cleared the operator's notes")));
        // Also when the end was never reported.
        script_link(&m, 1);
        m.attempt(false);
        m.began(1);
        assert_eq!(
            m.close_all(|_| panic!("closed the operator's link")),
            Ok(())
        );
    }

    #[test]
    fn only_the_scripts_links_are_closed() {
        let m = LinkMarks::new();
        m.attempt(false);
        m.began(0);
        script_link(&m, 1);
        script_link(&m, 3);
        let mut closed = std::vec::Vec::new();
        let r = m.close_all(|c| {
            closed.push(c);
            m.ended(3); // the other one ends meanwhile
            true
        });
        assert_eq!((r, closed.as_slice()), (Ok(()), &[1u8][..]));
    }

    #[test]
    fn a_link_that_does_not_close_is_named_and_tried_again() {
        let m = LinkMarks::new();
        script_link(&m, 0);
        script_link(&m, 2);
        assert_eq!(m.close_all(|c| c == 0), Err(2));
        assert!(!m.is_script(0) && m.is_script(2));
        assert_eq!(m.close_all(|c| c == 2), Ok(()));
        assert_eq!(m.close_all(|_| panic!("nothing left")), Ok(()));
    }

    #[test]
    fn a_late_link_is_marked_whenever_it_comes_up() {
        let m = LinkMarks::new();
        m.attempt(true);
        assert!(m.attempt_is_script());
        m.began(2); // long after the script's connect timed out
        assert!(m.is_script(2) && !m.attempt_is_script());
        // The next link is not its.
        m.began(3);
        assert!(!m.is_script(3));
        // A failed attempt leaves nothing for the next one either.
        m.attempt(true);
        m.attempt_over();
        m.began(0);
        assert!(!m.is_script(0));
    }

    #[test]
    fn what_an_ended_link_left_is_cleared_by_the_reset() {
        let m = LinkMarks::new();
        script_link(&m, 0); // ends by itself
        m.ended(0);
        script_link(&m, 1); // does not close
        assert!(!m.drop_traces(|c| {
            assert_eq!(c, 0);
            false // the stack is busy
        }));
        let mut cleared = std::vec::Vec::new();
        assert!(m.drop_traces(|c| {
            cleared.push(c);
            true
        }));
        assert_eq!(cleared, [0]);
        assert!(m.drop_traces(|_| panic!("cleared twice")));
    }

    #[test]
    fn a_stopped_stack_leaves_no_mark() {
        let m = LinkMarks::new();
        script_link(&m, 0);
        m.attempt(true);
        m.all_gone();
        assert!(!m.attempt_is_script());
        assert_eq!(m.close_all(|_| panic!("no link is left")), Ok(()));
        assert!(m.drop_traces(|_| panic!("nothing is left")));
    }

    #[test]
    fn a_number_out_of_range_marks_nothing() {
        let m = LinkMarks::new();
        script_link(&m, 32);
        assert!(!m.is_script(32) && !m.is_script(0));
    }

    /// A camera whose settings are (source, width).
    struct Cam {
        owner: CameraOwner<(u8, u16)>,
        now: Cell<Option<(u8, u16)>>,
        refuse: Cell<bool>,
    }

    impl Cam {
        fn new(now: Option<(u8, u16)>) -> Self {
            Self {
                owner: CameraOwner::new(),
                now: Cell::new(now),
                refuse: Cell::new(false),
            }
        }
        // The driver's own open and close, as the operator calls them.
        fn open(&self, s: (u8, u16)) -> bool {
            self.owner.operators();
            if self.refuse.get() {
                return false;
            }
            self.now.set(Some(s));
            true
        }
        fn close(&self) {
            self.owner.operators();
            self.now.set(None);
        }
        fn script_open(&self, s: (u8, u16)) -> bool {
            self.owner.by_script(|| self.now.get(), || self.open(s))
        }
        fn script_close(&self) {
            self.owner.by_script(|| self.now.get(), || self.close());
        }
        fn undo(&self) -> bool {
            self.owner.undo_script(|s| self.open(s), || self.close())
        }
        fn reset(&self) -> Option<(u8, u16)> {
            self.undo();
            self.now.get()
        }
    }

    #[test]
    fn a_camera_the_script_opened_is_closed() {
        let c = Cam::new(None);
        assert!(c.script_open((1, 640)));
        assert!(c.script_open((2, 320)));
        // A refused open leaves the script's camera open.
        c.refuse.set(true);
        assert!(!c.script_open((3, 100)));
        assert_eq!(c.reset(), None);
    }

    #[test]
    fn the_operators_camera_comes_back_with_its_settings() {
        let c = Cam::new(Some((1, 1920)));
        c.script_open((2, 640));
        c.script_open((2, 320));
        assert_eq!(c.reset(), Some((1, 1920)));
        // Also after the script closed it.
        c.script_open((2, 640));
        c.script_close();
        assert_eq!(c.reset(), Some((1, 1920)));
        assert_eq!(c.reset(), Some((1, 1920)));
    }

    #[test]
    fn a_camera_that_cannot_come_back_is_closed() {
        let c = Cam::new(Some((1, 1920)));
        c.script_open((2, 640));
        c.refuse.set(true);
        assert!(!c.undo(), "the operator must be told");
        assert_eq!(c.now.get(), None);
        // Said once; and a script's own camera is no loss to the operator.
        assert!(c.undo());
        let c = Cam::new(None);
        c.script_open((2, 640));
        c.refuse.set(true);
        assert!(c.undo());
    }

    #[test]
    fn an_unchanged_camera_is_not_opened_again() {
        let c = Cam::new(Some((1, 1920)));
        c.script_open((1, 1920));
        assert!(c
            .owner
            .undo_script(|_| panic!("opened again"), || panic!("closed")));
        assert_eq!(c.now.get(), Some((1, 1920)));
    }

    #[test]
    fn what_the_operator_does_later_stays() {
        let c = Cam::new(Some((1, 1920)));
        c.script_open((2, 640));
        c.open((3, 800));
        assert_eq!(c.reset(), Some((3, 800)));
        // `detect on source=view` takes the open one as it is.
        c.script_open((2, 640));
        c.owner.operators();
        assert_eq!(c.reset(), Some((2, 640)));
        // Closed by the operator: it stays closed.
        c.script_open((1, 100));
        c.close();
        assert_eq!(c.reset(), None);
    }

    #[test]
    fn every_problem_names_a_way_out() {
        use ResetProblem as P;
        assert_eq!(problem_text(&[]), None);
        for p in [
            P::NotBuilt,
            P::ScriptRunning,
            P::NoInterpreter,
            P::Drawing,
            P::Video,
            P::Link(0),
            P::LinkAttempt,
            P::BluetoothBusy,
        ] {
            let t = problem_text(&[p]).unwrap();
            assert!(
                t.split_once("; ").is_some_and(|(_, way)| way.len() > 8),
                "{t}"
            );
        }
        assert_eq!(
            problem_text(&[P::Link(2)]).unwrap(),
            "bt: connection 2 made by a script did not close; type bt disconnect 2, or bt off then bt on"
        );
        assert!(problem_text(&[P::Video, P::Link(1)])
            .unwrap()
            .contains(" | bt: connection 1"));
    }

    #[test]
    fn the_operators_theme_comes_back() {
        let t = Choice::new(1);
        t.set(3); // Alt+T
        t.set_by_script(0);
        t.set_by_script(4);
        assert_eq!(t.get(), 4);
        t.forget_script();
        assert_eq!(t.get(), 3);
        t.forget_script();
        assert_eq!(t.get(), 3);
    }

    #[test]
    fn a_theme_the_operator_chose_after_the_script_stays() {
        let t = Choice::new(1);
        t.set_by_script(0);
        t.set(2);
        t.forget_script();
        assert_eq!(t.get(), 2);
    }

    #[test]
    fn a_choice_the_operator_took_over_stays() {
        // `detect on source=view` on the camera a script chose: the reset
        // must not switch the un-indexed reads to another camera.
        let sel = Choice::new(0);
        sel.set_by_script(1);
        sel.keep();
        sel.forget_script();
        assert_eq!(sel.get(), 1);
        // It is the operator's now: that is what a later script gives back.
        sel.set_by_script(0);
        sel.forget_script();
        assert_eq!(sel.get(), 1);
    }

    #[test]
    fn a_camera_opened_after_the_choice_came_back_stays_the_operators() {
        // `detect on source=camera` drops a script's choice before it opens
        // the camera: the reset then changes nothing under the detector.
        let sel = Choice::new(0);
        sel.set_by_script(1);
        sel.forget_script();
        let opened = sel.get();
        assert_eq!(opened, 0);
        sel.forget_script();
        assert_eq!(sel.get(), opened);
    }
}

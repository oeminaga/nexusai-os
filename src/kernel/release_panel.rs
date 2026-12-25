//! The device's own panel in front of a set of results an app wants to send
//! (pure leaf, 2026-12-24): what it shows, what a key does and in which order
//! things happen.  Screen, keyboard, serial line and the user store are behind
//! [`Io`] (glue `release_panel_ui`).
//!
//! * Patient and values are handed to the panel only after a clinician has
//!   signed in ([`Panel::confirm`]), so they cannot be shown earlier.
//! * Only `yes` and Enter release the set.  Everything else ends the panel,
//!   and nothing was sent.
//! * Password and code leave the panel once, in [`SignIn`]; a [`View`] has
//!   stars in their place.
//! * Input from before a question was on the screen never answers it.

use super::med_send_flow::{Flow, NotReleased, Release, ANSWER_MS};
use alloc::string::String;
use alloc::vec::Vec;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Back,
    Enter,
    Esc,
}

/// What the clinician typed.  No `Debug`: it must not reach a log.
pub struct SignIn {
    pub user: Zeroizing<String>,
    pub password: Zeroizing<String>,
    pub code: Zeroizing<String>,
}

pub enum Event {
    Redraw,
    /// The next field is open.
    Next,
    SignIn(SignIn),
    Yes,
    Cancelled(&'static str),
}

/// What may be on the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub lines: Vec<String>,
    pub prompt: &'static str,
    /// Password and code as stars.
    pub typed: String,
    /// Keys count from now on; before that the prompt is not shown.
    pub open: bool,
}

pub const CANCELLED: &str = "cancelled at the device";
pub const LATE: &str = "no answer within 2 minutes";

const PROMPTS: [&str; 3] = ["User", "Password", "Code"];
/// Longest input in characters.  The room is taken at once: a text that grows
/// leaves copies of a password in freed memory.
const TYPED_MAX: usize = 128;

fn field() -> Zeroizing<String> {
    Zeroizing::new(String::with_capacity(TYPED_MAX * 4))
}

pub struct Panel {
    lines: Vec<String>,
    /// User, password, code.
    fields: [Zeroizing<String>; 3],
    /// The open one of `fields`; past them the answer is asked for.
    at: usize,
    question: &'static str,
    answer: String,
    until_ms: u64,
}

impl Panel {
    /// `lines`: who asks for what.  No patient data.
    #[must_use]
    pub fn new(lines: Vec<String>, now_ms: u64) -> Self {
        Self {
            lines,
            fields: [field(), field(), field()],
            at: 0,
            question: "",
            answer: String::new(),
            until_ms: now_ms.saturating_add(ANSWER_MS),
        }
    }

    #[must_use]
    pub fn late(&self, now_ms: u64) -> bool {
        now_ms > self.until_ms
    }

    pub fn key(&mut self, k: Key, now_ms: u64) -> Event {
        if self.late(now_ms) {
            return Event::Cancelled(LATE);
        }
        match k {
            Key::Esc => return Event::Cancelled(CANCELLED),
            Key::Enter => return self.enter(now_ms),
            Key::Back => {
                self.open().pop();
            }
            Key::Char(c) => {
                let t = self.open();
                if t.chars().count() < TYPED_MAX {
                    t.push(c);
                }
            }
        }
        Event::Redraw
    }

    fn open(&mut self) -> &mut String {
        match self.fields.get_mut(self.at) {
            Some(f) => f,
            None => &mut self.answer,
        }
    }

    fn enter(&mut self, now_ms: u64) -> Event {
        if self.at >= PROMPTS.len() {
            return if self.answer == "yes" {
                Event::Yes
            } else {
                Event::Cancelled(CANCELLED)
            };
        }
        if self.open().is_empty() {
            return Event::Redraw;
        }
        self.until_ms = now_ms.saturating_add(ANSWER_MS);
        if self.at + 1 < PROMPTS.len() {
            self.at += 1;
            return Event::Next;
        }
        let [user, password, code] =
            core::mem::replace(&mut self.fields, [(); 3].map(|()| field()));
        self.at = 0;
        Event::SignIn(SignIn {
            user,
            password,
            code,
        })
    }

    /// A clinician has signed in: show the set and ask.
    pub fn confirm(&mut self, lines: Vec<String>, question: &'static str, now_ms: u64) {
        self.lines.extend(lines);
        self.question = question;
        self.at = PROMPTS.len();
        self.until_ms = now_ms.saturating_add(ANSWER_MS);
    }

    #[must_use]
    pub fn view(&self) -> View {
        let typed = self
            .fields
            .get(self.at)
            .map_or(self.answer.as_str(), |f| f.as_str());
        let typed = match self.at {
            1 | 2 => "*".repeat(typed.chars().count()),
            _ => typed.into(),
        };
        View {
            lines: self.lines.clone(),
            prompt: PROMPTS.get(self.at).copied().unwrap_or(self.question),
            typed,
            open: true,
        }
    }
}

/// Keys from the bytes of a serial line.
#[derive(Default)]
pub struct Serial {
    /// The last byte was a CR: a LF after it is the same Enter.
    cr: bool,
    utf8: Zeroizing<Vec<u8>>,
}

impl Serial {
    pub fn byte(&mut self, b: u8) -> Option<Key> {
        let after_cr = core::mem::replace(&mut self.cr, b == b'\r');
        if b < 0x80 {
            self.utf8.clear();
        }
        match b {
            b'\n' if after_cr => None,
            b'\r' | b'\n' => Some(Key::Enter),
            0x08 | 0x7f => Some(Key::Back),
            // Ctrl-C and ESC, also the ESC of an arrow key.
            0x03 | 0x1b => Some(Key::Esc),
            0x20..=0x7e => Some(Key::Char(char::from(b))),
            0..=0x1f => None,
            _ => self.wide(b),
        }
    }

    /// One byte of a character of several.
    fn wide(&mut self, b: u8) -> Option<Key> {
        if b >= 0xc0 {
            self.utf8.clear();
        }
        self.utf8.push(b);
        let done = core::str::from_utf8(&self.utf8);
        let c = done.ok().and_then(|s| s.chars().next());
        if c.is_some() || self.utf8.len() >= 4 {
            self.utf8.clear();
        }
        c.map(Key::Char)
    }
}

pub trait Io {
    fn now_ms(&self) -> u64;
    /// Forget everything typed so far, and every key still held down.
    fn fresh(&mut self);
    /// The next key; `None` after a short wait without one.
    fn key(&mut self) -> Option<Key>;
    fn show(&mut self, v: &View) -> Result<(), &'static str>;
    /// The user number of a clinician, or why not.
    fn sign_in(&mut self, s: SignIn) -> Result<u32, &'static str>;
}

/// Ask a clinician to release `flow`.  `Err` says why not; nothing was sent
/// then.  `head` tells who asks for what, without patient data.
pub fn run(mut flow: Flow, head: Vec<String>, io: &mut impl Io) -> Result<Release, &'static str> {
    let mut p = Panel::new(head, io.now_ms());
    let mut clinician = None;
    flow.asked(io.now_ms());
    question(&p, io)?;
    loop {
        let k = io.key();
        let now = io.now_ms();
        if p.late(now) {
            return Err(LATE);
        }
        let Some(k) = k else { continue };
        match p.key(k, now) {
            Event::Redraw => io.show(&p.view())?,
            Event::Next => {
                flow.asked(now);
                io.show(&p.view())?;
            }
            Event::SignIn(s) => {
                flow.asked(now);
                let user = io.sign_in(s)?;
                let now = io.now_ms();
                flow.asked(now);
                p.confirm(flow.lines(now), flow.question(), now);
                question(&p, io)?;
                clinician = Some(user);
            }
            Event::Yes => {
                let user = clinician.ok_or(CANCELLED)?;
                return flow.confirmed(user, now).map_err(NotReleased::as_str);
            }
            Event::Cancelled(why) => return Err(why),
        }
    }
}

/// Show a new question; only what is typed after that answers it.
fn question(p: &Panel, io: &mut impl Io) -> Result<(), &'static str> {
    let v = p.view();
    io.show(&View {
        open: false,
        ..v.clone()
    })?;
    io.fresh();
    io.show(&v)
}

#[cfg(test)]
mod tests {
    use super::super::med_send::{DeviceId, Mode, Part, Reading};
    use super::super::med_send_flow::{App, Checked, Offer, Subject};
    use super::*;
    use std::collections::VecDeque;
    use std::{format, vec};

    const NOW: u64 = 1_780_000_000;
    const T: u64 = 50_000;

    fn flow() -> Flow {
        let who = Subject {
            id: "12345".into(),
            authority: String::new(),
            authority_oid: String::new(),
            id_type: "MR".into(),
            family: "ZEBRANAME".into(),
            given: "Ann".into(),
            birth: "19800101".into(),
            sex: "F".into(),
            visit: None,
            fhir_id: None,
        };
        let device = DeviceId {
            peer: [1; 32],
            sys_id: [2; 8],
        };
        let id = device.short();
        let offer = Offer {
            device,
            label: "cart 7".into(),
            readings: vec![Reading {
                numbers: vec![4],
                name: "SpO2".into(),
                panel: None,
                parts: vec![Part {
                    loinc: "1-1".into(),
                    also: vec![],
                    mdc: 1,
                    name: "SpO2".into(),
                    value: "97".into(),
                    ucum: "%".into(),
                }],
                at_unix: NOW,
                stamped: true,
            }],
            left: vec![],
        };
        let app = App {
            user: 0x8000_0028,
            hash: 7,
        };
        let f = Flow::prepared("ehr", Mode::Test, app, who, T);
        let f = f.named(vec![offer], None, (NOW, T), &id, &[4]);
        f.unwrap_or_else(|_| panic!("the reading is offered"))
    }

    fn head() -> Vec<String> {
        vec!["App tally wants to send results to ehr".into()]
    }

    fn typed(p: &mut Panel, s: &str) -> Event {
        for c in s.chars() {
            assert!(matches!(p.key(Key::Char(c), T), Event::Redraw));
        }
        p.key(Key::Enter, T)
    }

    fn at_yes() -> Panel {
        let mut p = Panel::new(head(), T);
        p.confirm(vec!["ZEBRANAME".into()], "Type yes to send.", T);
        p
    }

    #[test]
    fn a_sign_in_comes_out_once_and_never_shows() {
        let mut p = Panel::new(head(), T);
        assert_eq!(p.view().prompt, "User");
        // An empty field stays open.
        assert!(matches!(p.key(Key::Enter, T), Event::Redraw));
        assert!(matches!(typed(&mut p, "nurse"), Event::Next));
        assert_eq!((p.view().prompt, p.view().typed.as_str()), ("Password", ""));
        for c in "Pass!x".chars() {
            p.key(Key::Char(c), T);
        }
        p.key(Key::Back, T);
        assert_eq!(p.view().typed, "*****");
        assert!(matches!(p.key(Key::Enter, T), Event::Next));
        for c in "123456".chars() {
            p.key(Key::Char(c), T);
        }
        assert_eq!(
            (p.view().prompt, p.view().typed.as_str()),
            ("Code", "******")
        );
        assert!(!format!("{:?}", p.view()).contains("Pass"));
        let Event::SignIn(s) = p.key(Key::Enter, T) else {
            panic!("no sign-in")
        };
        assert_eq!(
            (s.user.as_str(), s.password.as_str(), s.code.as_str()),
            ("nurse", "Pass!", "123456")
        );
        assert!(p.fields.iter().all(|f| f.is_empty()));
    }

    #[test]
    fn a_password_never_moves_while_it_is_typed() {
        let mut p = Panel::new(head(), T);
        typed(&mut p, "nurse");
        let at = p.fields[1].as_ptr();
        for _ in 0..TYPED_MAX + 40 {
            p.key(Key::Char('\u{1F600}'), T);
        }
        assert_eq!(p.fields[1].as_ptr(), at);
        assert_eq!(p.view().typed.len(), TYPED_MAX);
    }

    #[test]
    fn only_yes_is_yes() {
        assert!(matches!(typed(&mut at_yes(), "yes"), Event::Yes));
        for s in ["YES", "Yes", "y", "yes ", " yes", "yess", "", "no", "ja"] {
            let e = typed(&mut at_yes(), s);
            assert!(matches!(e, Event::Cancelled(CANCELLED)), "{s:?}");
        }
        // What is shown here is what counts.
        let mut p = at_yes();
        for c in "yess".chars() {
            p.key(Key::Char(c), T);
        }
        p.key(Key::Back, T);
        assert_eq!(p.view().typed, "yes");
        assert!(matches!(p.key(Key::Enter, T), Event::Yes));
    }

    #[test]
    fn esc_and_two_minutes_end_it() {
        for mut p in [Panel::new(head(), T), at_yes()] {
            assert!(matches!(p.key(Key::Esc, T), Event::Cancelled(CANCELLED)));
        }
        for mut p in [Panel::new(head(), T), at_yes()] {
            assert!(!p.late(T + ANSWER_MS));
            assert!(p.late(T + ANSWER_MS + 1));
            let e = p.key(Key::Char('y'), T + ANSWER_MS + 1);
            assert!(matches!(e, Event::Cancelled(LATE)));
        }
        // A finished field gives the next one its own two minutes, a letter
        // does not.
        let mut p = Panel::new(head(), T);
        p.key(Key::Char('n'), T + ANSWER_MS);
        assert!(p.late(T + ANSWER_MS + 1));
        p.key(Key::Enter, T + ANSWER_MS);
        assert!(!p.late(T + 2 * ANSWER_MS));
    }

    #[test]
    fn a_serial_line_gives_keys() {
        let mut s = Serial::default();
        let mut all = |b: &[u8]| b.iter().filter_map(|b| s.byte(*b)).collect::<Vec<_>>();
        assert_eq!(
            all(b"a\r\nb\n"),
            [Key::Char('a'), Key::Enter, Key::Char('b'), Key::Enter]
        );
        assert_eq!(all(b"\r\r"), [Key::Enter, Key::Enter]);
        assert_eq!(all(b"\x7f\x08"), [Key::Back, Key::Back]);
        assert_eq!(all(b"\x03\x1b"), [Key::Esc, Key::Esc]);
        assert_eq!(all("ü".as_bytes()), [Key::Char('ü')]);
        // A broken character is dropped, the next one counts.
        assert_eq!(all(b"\xc3a\xffb\x01"), [Key::Char('a'), Key::Char('b')]);
    }

    struct Fake {
        now: u64,
        /// What is typed after each [`Io::fresh`].
        script: VecDeque<Vec<Key>>,
        waiting: VecDeque<Key>,
        views: Vec<View>,
        user: Result<u32, &'static str>,
        /// A question is on the screen and old input was thrown away.
        clean: bool,
        idle_ms: u64,
        fits: bool,
    }

    impl Io for Fake {
        fn now_ms(&self) -> u64 {
            self.now
        }
        fn fresh(&mut self) {
            assert!(!self.views.last().unwrap().open);
            self.waiting.clear();
            self.waiting
                .extend(self.script.pop_front().unwrap_or_default());
            self.clean = true;
        }
        fn key(&mut self) -> Option<Key> {
            assert!(self.clean && self.views.last().unwrap().open);
            let k = self.waiting.pop_front();
            if k.is_none() {
                self.now += self.idle_ms;
            }
            k
        }
        fn show(&mut self, v: &View) -> Result<(), &'static str> {
            self.views.push(v.clone());
            if self.fits {
                Ok(())
            } else {
                Err("too small")
            }
        }
        fn sign_in(&mut self, s: SignIn) -> Result<u32, &'static str> {
            assert_eq!(
                (s.user.as_str(), s.password.as_str(), s.code.as_str()),
                ("nurse", "pw", "000000")
            );
            self.clean = false;
            // Typed blind while the password was checked.
            self.waiting.extend(keys("yes\n"));
            self.user
        }
    }

    fn keys(s: &str) -> Vec<Key> {
        s.chars()
            .map(|c| if c == '\n' { Key::Enter } else { Key::Char(c) })
            .collect()
    }

    fn fake(script: &[&str]) -> Fake {
        Fake {
            now: T,
            script: script.iter().map(|s| keys(s)).collect(),
            waiting: keys("early\nyes\n").into(),
            views: vec![],
            user: Ok(3),
            clean: false,
            idle_ms: 1000,
            fits: true,
        }
    }

    const WHO: &str = "nurse\npw\n000000\n";

    fn seen(f: &Fake) -> String {
        format!("{:?}", f.views)
    }

    #[test]
    fn a_clinician_releases_what_was_shown() {
        let mut io = fake(&[WHO, "yes\n"]);
        let r = run(flow(), head(), &mut io).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r.checked, Checked::Clinician(3));
        assert_eq!(r.readings.len(), 1);
        let last = io.views.last().unwrap();
        assert_eq!(last.prompt, "This is a TEST. Type yes to send.");
        let text = last.lines.join("\n");
        for want in ["tally", "ZEBRANAME, Ann", "1980-01-01", "cart 7", "97 %"] {
            assert!(text.contains(want), "{want}: {text}");
        }
        assert!(!seen(&io).contains("pw") && !seen(&io).contains("000000"));
    }

    #[test]
    fn nothing_about_the_patient_before_a_clinician_signed_in() {
        for why in ["wrong password", "only a clinician may confirm the set"] {
            let mut io = fake(&[WHO, "yes\n"]);
            io.user = Err(why);
            assert_eq!(run(flow(), head(), &mut io).err(), Some(why));
            for no in ["ZEBRANAME", "97", "1980", "12345", "cart 7"] {
                assert!(!seen(&io).contains(no), "{no}");
            }
        }
    }

    #[test]
    fn typed_ahead_is_no_answer() {
        // `early` + `yes` wait before the panel, `yes` before the question:
        // nobody types anything else, so the two minutes end it.
        let mut io = fake(&[""]);
        assert_eq!(run(flow(), head(), &mut io).err(), Some(LATE));
        assert!(!seen(&io).contains("early"));
        let mut io = fake(&[WHO, ""]);
        assert_eq!(run(flow(), head(), &mut io).err(), Some(LATE));
        assert!(seen(&io).contains("ZEBRANAME"));
    }

    #[test]
    fn any_other_word_sends_nothing() {
        for w in ["no\n", "YES\n", "\n"] {
            let r = run(flow(), head(), &mut fake(&[WHO, w]));
            assert_eq!(r.err(), Some(CANCELLED));
        }
    }

    /// An app cannot be the clinician, whatever the user store says.
    #[test]
    fn an_app_number_is_no_clinician() {
        let mut io = fake(&[WHO, "yes\n"]);
        io.user = Ok(0x8000_0028);
        let why = "only a clinician may confirm the set";
        assert_eq!(run(flow(), head(), &mut io).err(), Some(why));
    }

    #[test]
    fn what_does_not_fit_is_not_released() {
        let mut io = fake(&[WHO, "yes\n"]);
        io.fits = false;
        assert_eq!(run(flow(), head(), &mut io).err(), Some("too small"));
    }
}

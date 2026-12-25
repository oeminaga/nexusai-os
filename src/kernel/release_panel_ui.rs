//! Screen, keyboard, serial line and user store behind the release panel
//! (glue, 2026-12-24; the rules are in the pure leaf `release_panel`).
//!
//! * The panel takes display 0, also from a whole-screen app or a live
//!   picture, and gives it back as it was.  The app cannot draw meanwhile: it
//!   waits in its call.  Whatever else draws is painted over at the next look.
//! * No screenshot and no recording has a picture of it (`vga::set_private`).
//! * The same questions run on the local console, which is all there is on a
//!   device without a display.  They are echoed only, never teed into a log.
//! * Keys typed before a question are thrown away, and keys typed here never
//!   reach the app.

use super::agent_ui::{for_each_wrapped, ACCENT, BG, HINT, PANEL, TEXT};
use super::med_send_flow::{Flow, Release};
use super::med_send_gate::Need;
use super::rbac::Role;
use super::release_panel::{run, Io, Key, Serial, SignIn, View};
use super::{font, live_pane_svc, svc, wallclock};
use crate::drivers::carried_keys::CarriedKeys;
use crate::drivers::uart::{self, Uart};
use crate::drivers::{vga, virtio_input};
use alloc::string::String;
use alloc::vec::Vec;
use zeroize::Zeroizing;

const TITLE: &str = "Release results";
const FOOTER: &str = "ENTER: next    ESC: cancel    nothing is sent before you type yes";
/// What the app hears when the sign-in failed.  Why is the clinician's to
/// know: it tells whether a user exists, is locked or has another role.
const NO_CLINICIAN: &str = "no clinician confirmed it";
/// How long the reason stays on the display.
const REASON_MS: u64 = 3_000;
const MARGIN: usize = 24;
/// Bytes that come one after the other are one input: the line has to be
/// quiet this long before a question counts as asked.
const QUIET_MS: u64 = 50;
const QUIET_MAX_MS: u64 = 2_000;

/// Ask a clinician to release `flow`.  `Err` = why not, in fixed words;
/// nothing was sent then.  `head`: who asks for what, without patient data.
pub fn ask(flow: Flow, head: Vec<String>) -> Result<Release, &'static str> {
    // Another part of the system would read the patient's values, and nobody
    // could answer.
    if uart::is_intercept_active() {
        return Err("refused while console output is captured");
    }
    if vga::is_private() {
        return Err("another release is on the screen");
    }
    // A person reads and types: not the script's computing time.
    svc::note_input_wait_begin();
    let mut screen = Screen::open();
    let r = run(flow, head, &mut screen);
    screen.close(r.as_ref().err().copied());
    svc::note_input_wait_end();
    r
}

/// What became of the set the clinician released: on the display for a
/// moment, before the app has it back (2026-12-24).  The caller says it on the
/// console.
pub fn outcome(text: &str) {
    if vga::is_private() || !super::agent_ui::display_active() {
        return;
    }
    svc::note_input_wait_begin();
    let mut screen = Screen::open();
    screen.reason(text);
    screen.give_back();
    svc::note_input_wait_end();
}

struct Screen {
    uart: Uart,
    serial: Serial,
    keyboard: Serial,
    carried: CarriedKeys,
    /// The line did not get quiet: what comes in is no answer.
    noisy: bool,
    /// The display the app draws on.
    display: usize,
    mode: (usize, usize, usize),
    /// May hold what the app showed of a patient: zeroed when it is dropped
    /// (2026-12-24).
    saved: Zeroizing<Vec<u32>>,
    view: Option<View>,
    /// `vga::gui_plane_writes` after the panel's own drawing.
    writes: u64,
}

/// Size and generation of display 0's mode.
fn mode() -> (usize, usize, usize) {
    let (w, h) = vga::display_resolution();
    (w, h, vga::mode_generation())
}

impl Screen {
    fn open() -> Self {
        vga::set_private(true);
        // Hardware planes lie above everything the panel draws.
        #[cfg(feature = "micropython")]
        super::ui_engine::live_camera_closed();
        vga::release_gui_present();
        super::demo_stream_hd::stop();
        live_pane_svc::plane_check(false);
        let display = vga::active_display();
        vga::set_active_display(0);
        let mode = mode();
        let mut saved = Zeroizing::new(Vec::new());
        let n = mode.0 * mode.1;
        // Without the room the screen is black afterwards, until the app has
        // drawn it again.
        if saved.try_reserve_exact(n).is_ok() {
            saved.resize(n, 0);
            vga::save_rect(0, 0, mode.0, mode.1, &mut saved);
        }
        Self {
            uart: Uart::new(),
            serial: Serial::default(),
            keyboard: Serial::default(),
            carried: virtio_input::carried_keys_at_open(false),
            noisy: false,
            display,
            mode,
            saved,
            view: None,
            writes: 0,
        }
    }

    fn close(mut self, why: Option<&'static str>) {
        let end = why.unwrap_or("confirmed");
        self.uart.write_echo(b"\r\n  ");
        self.uart.write_echo(end.as_bytes());
        self.uart.write_echo(b"\r\n");
        self.give_back();
    }

    fn give_back(mut self) {
        let (w, h, _) = mode();
        vga::begin_frame();
        if (w, h) == (self.mode.0, self.mode.1) && self.saved.len() == w * h {
            vga::restore_rect(0, 0, w, h, &self.saved);
        } else {
            vga::clear(0xFF00_0000);
        }
        vga::end_frame();
        // Only now: the picture must not hold a row of the panel.
        vga::set_private(false);
        vga::set_active_display(self.display);
        vga::screen_was_taken();
        self.quiet();
        virtio_input::window_keys_at_open(true);
    }

    /// Why the sign-in failed: here and nowhere else.
    fn not_signed_in(&mut self, why: &str) -> &'static str {
        self.uart.write_echo(b"\r\n  ");
        self.uart.write_echo(why.as_bytes());
        self.reason(why);
        NO_CLINICIAN
    }

    /// One line on the display for a moment.
    fn reason(&mut self, why: &str) {
        if !super::agent_ui::display_active() {
            return;
        }
        let v = View {
            lines: alloc::vec![why.into()],
            prompt: "",
            typed: String::new(),
            open: false,
        };
        if self.draw(&v).is_ok() {
            let until = wallclock::monotonic_ms().saturating_add(REASON_MS);
            while wallclock::monotonic_ms() < until {
                svc::service_pump(svc::PumpOrigin::GuiEventLoop);
            }
        }
    }

    /// Throw away what waits on the serial line and what still arrives of it.
    fn quiet(&mut self) {
        let start = wallclock::monotonic_ms();
        let mut last = start;
        loop {
            let now = wallclock::monotonic_ms();
            if self.uart.read_byte_nonblocking().is_some() {
                last = now;
            }
            self.noisy = now.saturating_sub(start) > QUIET_MAX_MS;
            if self.noisy || now.saturating_sub(last) > QUIET_MS {
                return;
            }
        }
    }

    fn draw(&mut self, v: &View) -> Result<(), &'static str> {
        if !super::agent_ui::display_active() {
            return Ok(());
        }
        let (w, h) = vga::display_resolution();
        let fits = |scale: &usize| {
            let mut n = 0;
            each_line(v, w, *scale, |_| n += 1);
            // Title, lines, prompt, input box, footer.
            64 + (n + 1) * 18 * scale + 24 * scale + 12 + 40 <= h
        };
        // Whatever does not fit would be released unseen.
        let Some(scale) = [2, 1].into_iter().find(|s| fits(s)) else {
            return Err("the display is too small for every line");
        };
        vga::begin_frame();
        vga::clear(BG);
        font::draw_str_scaled(MARGIN, 16, TITLE, ACCENT, None, 2);
        let mut y = 64;
        each_line(v, w, scale, |l| {
            font::draw_str_scaled(MARGIN, y, l, TEXT, None, scale);
            y += 18 * scale;
        });
        if v.open {
            y += 12;
            font::draw_str_scaled(MARGIN, y, v.prompt, ACCENT, None, scale);
            y += 18 * scale;
            vga::fill_rect(MARGIN, y, w.saturating_sub(2 * MARGIN), 24 * scale, PANEL);
            let mut typed = v.typed.clone();
            typed.push('_');
            // The end, where the next character goes.
            let room = columns(w, scale).saturating_sub(2);
            let skip = typed.chars().count().saturating_sub(room);
            let typed: String = typed.chars().skip(skip).collect();
            font::draw_str_scaled(MARGIN + 8, y + 4 * scale, &typed, TEXT, None, scale);
        }
        font::draw_str_scaled(MARGIN, h.saturating_sub(28), FOOTER, HINT, None, 1);
        vga::end_frame();
        self.writes = vga::gui_plane_writes();
        self.mode = (self.mode.0, self.mode.1, vga::mode_generation());
        Ok(())
    }

    /// Something else drew: the panel stays on top.
    fn mend(&mut self) {
        let drawn = self.writes == vga::gui_plane_writes();
        if drawn && self.mode.2 == vga::mode_generation() {
            return;
        }
        if let Some(v) = self.view.take() {
            // It fitted before; in a smaller mode the next question says so.
            if self.draw(&v).is_err() {
                self.noisy = true;
            }
            self.view = Some(v);
        }
    }

    fn echo(&mut self, v: &View) {
        if !v.open {
            self.uart.write_echo(b"\r\n");
            for l in &v.lines {
                self.uart.write_echo(b"\r\n  ");
                self.uart.write_echo(l.as_bytes());
            }
            return;
        }
        let same = |o: &View| o.open && o.prompt == v.prompt;
        // A line that is typed on is written again in its place.
        let start: &[u8] = if self.view.as_ref().is_some_and(same) {
            b"\r\x1b[K  "
        } else {
            b"\r\n  "
        };
        let gap: &[u8] = if v.prompt.ends_with('.') { b" " } else { b": " };
        for part in [start, v.prompt.as_bytes(), gap, v.typed.as_bytes()] {
            self.uart.write_echo(part);
        }
    }
}

fn columns(w: usize, scale: usize) -> usize {
    w.saturating_sub(2 * MARGIN) / (8 * scale)
}

fn each_line(v: &View, w: usize, scale: usize, mut f: impl FnMut(&str)) {
    for l in &v.lines {
        for_each_wrapped(l, columns(w, scale), &mut f);
    }
}

impl Io for Screen {
    fn now_ms(&self) -> u64 {
        wallclock::monotonic_ms()
    }

    fn fresh(&mut self) {
        self.quiet();
        self.serial = Serial::default();
        self.keyboard = Serial::default();
        self.carried = virtio_input::carried_keys_at_open(false);
    }

    fn key(&mut self) -> Option<Key> {
        if self.noisy {
            return Some(Key::Esc);
        }
        // The listeners keep running, as below any other window.
        svc::service_pump(svc::PumpOrigin::GuiEventLoop);
        virtio_input::poll_all_foreground_gui();
        self.mend();
        while let Some(ev) = virtio_input::pop_key_event() {
            if self.carried.swallows(ev.code, ev.pressed) || !ev.pressed {
                continue;
            }
            // Several bytes = an arrow or function key.
            if let Some((b, 1)) = virtio_input::scancode_to_bytes(ev.code) {
                if let Some(k) = self.keyboard.byte(b[0]) {
                    return Some(k);
                }
            }
        }
        self.carried.queue_empty(virtio_input::is_key_down);
        while let Some(b) = self.uart.read_byte_nonblocking() {
            if let Some(k) = self.serial.byte(b) {
                return Some(k);
            }
        }
        None
    }

    fn show(&mut self, v: &View) -> Result<(), &'static str> {
        self.draw(v)?;
        self.echo(v);
        self.view = Some(v.clone());
        Ok(())
    }

    fn sign_in(&mut self, s: SignIn) -> Result<u32, &'static str> {
        use super::med_send_cli::refused;
        self.uart.write_echo(b"\r\n  checking the sign-in ...");
        let user = super::user_cli::sign_in(Some((&s.user, &s.password, &s.code)));
        drop(s);
        let user = user.map_err(|e| {
            refused(u32::MAX, "send/refused-sign-in");
            self.not_signed_in(e.message())
        })?;
        if !Need::Clinician.met(user.role == Role::Admin, user.role == Role::Clinician) {
            refused(user.id, "send/refused-role");
            return Err(self.not_signed_in("only a clinician may release results"));
        }
        #[cfg(feature = "fault-injection")]
        super::med_app_svc::probe::at_question();
        Ok(user.id)
    }
}

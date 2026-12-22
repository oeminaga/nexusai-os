//! Reusable agent ⟷ user interaction surface (2026-06-03).
//!
//! Shared by ALL agents (this is a multi-agent OS): an agent can ASK the user a
//! question or SHOW configuration, and it renders on the GUI when a display is
//! active, falling back to the console otherwise.
//!
//! Crucially this is drawn DIRECTLY in Rust (framebuffer + the `virtio_input` key
//! queue) — it never touches `MicroPython` / gui.py, so it cannot hit the GC
//! corruption that plagues the Python widget framework.  Panels are modal and
//! blocking with a safety timeout so a missing keyboard can never hang the OS.

use crate::drivers::uart::Uart;
use crate::drivers::{vga, virtio_input};
use crate::kernel::font;
use alloc::string::String;

// ARGB theme.
const BG: u32 = 0xFF0F_1420;
const PANEL: u32 = 0xFF1B_2436;
const ACCENT: u32 = 0xFF4C_A0FF;
const TEXT: u32 = 0xFFEA_EEF5;
const HINT: u32 = 0xFF7C_879B;

// PC scancodes (Linux key codes from virtio_input).
const KEY_ESC: u16 = 1;
const KEY_BACKSPACE: u16 = 14;
const KEY_ENTER: u16 = 28;
const KEY_LSHIFT: u16 = 42;
const KEY_RSHIFT: u16 = 54;

/// True when a real framebuffer is available to draw on.
pub fn display_active() -> bool {
    let (w, h) = vga::display_resolution();
    w >= 320 && h >= 200
}

/// Unshifted scancode → character (US QWERTY), mirroring gui.py's `_KEYMAP`.
fn scancode_char(code: u16, shift: bool) -> Option<char> {
    let base = match code {
        2 => '1',
        3 => '2',
        4 => '3',
        5 => '4',
        6 => '5',
        7 => '6',
        8 => '7',
        9 => '8',
        10 => '9',
        11 => '0',
        12 => '-',
        13 => '=',
        16 => 'q',
        17 => 'w',
        18 => 'e',
        19 => 'r',
        20 => 't',
        21 => 'y',
        22 => 'u',
        23 => 'i',
        24 => 'o',
        25 => 'p',
        26 => '[',
        27 => ']',
        30 => 'a',
        31 => 's',
        32 => 'd',
        33 => 'f',
        34 => 'g',
        35 => 'h',
        36 => 'j',
        37 => 'k',
        38 => 'l',
        39 => ';',
        40 => '\'',
        41 => '`',
        43 => '\\',
        44 => 'z',
        45 => 'x',
        46 => 'c',
        47 => 'v',
        48 => 'b',
        49 => 'n',
        50 => 'm',
        51 => ',',
        52 => '.',
        53 => '/',
        57 => ' ',
        _ => return None,
    };
    if !shift {
        return Some(base);
    }
    // Shifted forms.
    let shifted = match base {
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        '-' => '_',
        '=' => '+',
        '[' => '{',
        ']' => '}',
        ';' => ':',
        '\'' => '"',
        '`' => '~',
        '\\' => '|',
        ',' => '<',
        '.' => '>',
        '/' => '?',
        'a'..='z' => ((base as u8) - 32) as char,
        other => other,
    };
    Some(shifted)
}

/// The keys that close a window and also end a panel.
const CARRIED: [u16; 2] = [KEY_ESC, KEY_ENTER];

/// Keys still down from whatever was on screen before a panel opened
/// (2026-11-28, QEMU-diagnosed on the Refine picker).  A generated window
/// closes on the PRESS of ESC (or ENTER on its Close button); the panel that
/// follows opened before the release was processed, so the queued or
/// auto-repeated press of that same key ended the panel at once - Refine
/// was cancelled (ESC) or "Done" was picked (ENTER) with nobody choosing.
/// A panel therefore starts with an empty key queue and ignores ESC / ENTER
/// until that key has been seen released.
struct CarriedKeys {
    held: [bool; 2],
}

impl CarriedKeys {
    fn at_open() -> Self {
        // Process what is already queued (the release, when it arrived).
        virtio_input::poll_all_foreground_gui();
        while virtio_input::pop_key_event().is_some() {}
        Self {
            held: CARRIED.map(virtio_input::is_key_down),
        }
    }

    /// Call after each input poll: a key that is up again counts from now on.
    fn refresh(&mut self) {
        for (held, &code) in self.held.iter_mut().zip(CARRIED.iter()) {
            if *held && !virtio_input::is_key_down(code) {
                *held = false;
            }
        }
    }

    fn swallows(&self, code: u16) -> bool {
        CARRIED
            .iter()
            .zip(self.held.iter())
            .any(|(&c, &held)| held && c == code)
    }
}

fn shift_held() -> bool {
    virtio_input::is_key_down(KEY_LSHIFT) || virtio_input::is_key_down(KEY_RSHIFT)
}

fn now_ticks() -> u64 {
    crate::kernel::metrics::uptime_ticks()
}

/// Word-wrap `body` to `cols` display columns and write each line via `f`.
///
/// 2026-10-27 (W7.22): column accounting is per-char via
/// `unicode_width::char_width` (CJK/wide chars occupy two cells) and every
/// slice lands on a UTF-8 char boundary — the old byte-window logic could
/// split a multi-byte codepoint at the wrap column and panic.
fn for_each_wrapped<F: FnMut(&str)>(body: &str, cols: usize, mut f: F) {
    let cols = cols.max(8);
    for raw in body.split('\n') {
        if raw.is_empty() {
            f("");
            continue;
        }
        let mut start = 0usize; // byte index of the current wrapped-line start
        while start < raw.len() {
            // Advance from `start` until the next char would overflow `cols`.
            let mut col = 0usize;
            let mut end = raw.len(); // first byte offset that does NOT fit
                                     // Last in-window space byte index (a space at the line start
                                     // does not count as a break opportunity).
            let mut last_space: Option<usize> = None;
            for (off, ch) in raw[start..].char_indices() {
                let cw = crate::kernel::unicode_width::char_width(ch);
                if col + cw > cols {
                    end = start + off;
                    break;
                }
                col += cw;
                if ch == ' ' && start + off > start {
                    last_space = Some(start + off);
                }
            }
            if end == raw.len() {
                // The whole remainder fits on this line.
                f(raw[start..].trim_end());
                break;
            }
            // Break at the last in-window space when there is one, otherwise
            // hard-split at `end`; a space break consumes the space.
            let (brk, next) = match last_space {
                Some(sp) => (sp, sp + 1),
                None => (end, end),
            };
            f(raw[start..brk].trim_end());
            start = next;
        }
    }
}

fn draw_panel_frame(title: &str) -> (usize, usize) {
    let (w, h) = vga::display_resolution();
    vga::begin_frame();
    vga::clear(BG);
    font::draw_str_scaled(24, 16, title, ACCENT, None, 3);
    (w, h)
}

/// Show a read-only text panel (e.g. a configuration dump).  Always echoes to
/// the console; additionally renders a modal framebuffer panel when a display is
/// active (ESC or the timeout dismisses it).
pub fn show_text_panel(title: &str, body: &str, uart: &mut Uart) {
    // Console first — always available, scrollable in the terminal.
    uart.write_line("");
    uart.write_line(title);
    for line in body.split('\n') {
        uart.write_line(line);
    }

    if !display_active() {
        return;
    }

    let (w, h) = vga::display_resolution();
    let cols = (w.saturating_sub(48)) / 8; // CHAR_W=8 at scale 1
    let line_h = 18usize;
    let body_top = 64usize;
    let max_rows = (h.saturating_sub(body_top + 40)) / line_h;

    // Render one screenful starting at scroll-line `top`.
    let render = |top: usize| {
        draw_panel_frame(title);
        let mut row = 0usize;
        let mut shown = 0usize;
        for_each_wrapped(body, cols, |line| {
            if row >= top && shown < max_rows {
                font::draw_str_scaled(24, body_top + shown * line_h, line, TEXT, None, 1);
                shown += 1;
            }
            row += 1;
        });
        font::draw_str_scaled(
            24,
            h.saturating_sub(28),
            "ESC: close    UP/DOWN: scroll",
            HINT,
            None,
            1,
        );
        vga::end_frame();
        row // total wrapped lines
    };

    let mut top = 0usize;
    let total = render(top);
    let deadline = now_ticks().saturating_add(timeout_ticks(120));
    let mut carried = CarriedKeys::at_open();
    loop {
        // 2026-09-29 (SVC / python-runtime-gui-02): a focused GUI used to take
        // SSH and every medical listener offline for its whole lifetime.
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::GuiEventLoop);
        virtio_input::poll_all_foreground_gui();
        carried.refresh();
        let mut dirty = false;
        while let Some(ev) = virtio_input::pop_key_event() {
            if !ev.pressed || carried.swallows(ev.code) {
                continue;
            }
            match ev.code {
                KEY_ESC => return,
                103 => {
                    // UP
                    top = top.saturating_sub(1);
                    dirty = true;
                }
                108
                    // DOWN
                    if top + max_rows < total => {
                        top += 1;
                        dirty = true;
                    }
                _ => {}
            }
        }
        if dirty {
            render(top);
        }
        if now_ticks() >= deadline {
            return;
        }
    }
}

/// Ask the user a question on the GUI (a modal prompt + input box) and return
/// the typed answer.  Returns `None` if no display is active (caller should use
/// the console clarification flow), if the user pressed ESC, or on timeout.
pub fn ask_gui(prompt: &str) -> Option<String> {
    if !display_active() {
        return None;
    }
    let (w, h) = vga::display_resolution();
    let mut buf = String::new();
    let cols = (w.saturating_sub(48)) / 8;

    let render = |buf: &str| {
        draw_panel_frame("Agent needs input");
        let mut y = 64usize;
        for_each_wrapped(prompt, cols, |line| {
            font::draw_str_scaled(24, y, line, TEXT, None, 1);
            y += 18;
        });
        y += 12;
        vga::fill_rect(24, y, w.saturating_sub(48), 40, PANEL);
        let mut shown = String::from(buf);
        shown.push('_');
        font::draw_str_scaled(34, y + 10, &shown, TEXT, None, 2);
        font::draw_str_scaled(
            24,
            h.saturating_sub(28),
            "ENTER: submit    ESC: cancel    BKSP: delete",
            HINT,
            None,
            1,
        );
        vga::end_frame();
    };

    render(&buf);
    // Mirror the prompt to the serial console so it can be answered from the
    // terminal (the input box draws on the display + reads the virtio keyboard).
    {
        let mut u = Uart::new();
        u.write_line("");
        u.write_line(prompt);
        u.write_line("  (type on the console, ENTER submits, Ctrl-C cancels)");
    }
    let mut console = crate::drivers::uart::Uart::new();
    let mut esc: u8 = 0;
    let mut deadline = now_ticks().saturating_add(timeout_ticks(120));
    let mut carried = CarriedKeys::at_open();
    loop {
        // 2026-09-29 (SVC / python-runtime-gui-02): a focused GUI used to take
        // SSH and every medical listener offline for its whole lifetime.
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::GuiEventLoop);
        virtio_input::poll_all_foreground_gui();
        carried.refresh();
        let mut dirty = false;
        let mut got_input = false;
        while let Some(ev) = virtio_input::pop_key_event() {
            if !ev.pressed || carried.swallows(ev.code) {
                continue;
            }
            got_input = true;
            match ev.code {
                KEY_ESC => return None,
                KEY_ENTER => return Some(buf),
                KEY_BACKSPACE => {
                    buf.pop();
                    dirty = true;
                }
                code => {
                    if let Some(ch) = scancode_char(code, shift_held()) {
                        buf.push(ch);
                        dirty = true;
                    }
                }
            }
        }
        // Serial console text input (printable + backspace + ENTER + Ctrl-C).
        while let Some(b) = console.read_byte_nonblocking() {
            got_input = true;
            if esc == 1 {
                esc = if b == b'[' { 2 } else { 0 };
                continue;
            }
            if esc == 2 {
                esc = 0; // discard the final arrow byte
                continue;
            }
            match b {
                b'\r' | b'\n' => return Some(buf),
                0x03 => return None, // Ctrl-C
                0x1b => esc = 1,
                0x08 | 0x7f if buf.pop().is_some() => {
                    console.write_byte(0x08);
                    console.write_byte(b' ');
                    console.write_byte(0x08);
                    dirty = true;
                }
                0x20..=0x7e => {
                    buf.push(b as char);
                    console.write_byte(b);
                    dirty = true;
                }
                _ => {}
            }
        }
        if dirty {
            render(&buf);
        }
        if got_input {
            // Idle timeout: only fires when the user walks away, never mid-typing.
            deadline = now_ticks().saturating_add(timeout_ticks(120));
        }
        if now_ticks() >= deadline {
            return None;
        }
    }
}

/// Pure key→outcome decision for the confirm modal (host-testable; no I/O).
/// Returns `Some(true)` on ENTER/'y', `Some(false)` on ESC/'n', `None` to keep
/// waiting.
pub fn confirm_key_outcome(code: u16) -> Option<bool> {
    match code {
        KEY_ENTER | 21 => Some(true), // 'y'
        KEY_ESC | 49 => Some(false),  // 'n'
        _ => None,
    }
}

/// Modal yes/no confirmation drawn in pure Rust.  ENTER/'y' = yes, ESC/'n' = no.
/// Returns `false` when no display is active or on the safety timeout, so a
/// destructive operation is never auto-approved.
pub fn confirm(title: &str, body: &str) -> bool {
    if !display_active() {
        return false;
    }
    let (w, h) = vga::display_resolution();
    let cols = (w.saturating_sub(48)) / 8;

    draw_panel_frame(title);
    let mut y = 64usize;
    for_each_wrapped(body, cols, |line| {
        font::draw_str_scaled(24, y, line, TEXT, None, 1);
        y += 18;
    });
    font::draw_str_scaled(
        24,
        h.saturating_sub(28),
        "ENTER / Y: yes        ESC / N: no",
        HINT,
        None,
        1,
    );
    vga::end_frame();

    let deadline = now_ticks().saturating_add(timeout_ticks(120));
    let mut carried = CarriedKeys::at_open();
    loop {
        // 2026-09-29 (SVC / python-runtime-gui-02): a focused GUI used to take
        // SSH and every medical listener offline for its whole lifetime.
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::GuiEventLoop);
        virtio_input::poll_all_foreground_gui();
        carried.refresh();
        while let Some(ev) = virtio_input::pop_key_event() {
            if !ev.pressed || carried.swallows(ev.code) {
                continue;
            }
            if let Some(outcome) = confirm_key_outcome(ev.code) {
                return outcome;
            }
        }
        if now_ticks() >= deadline {
            return false;
        }
    }
}

/// Pure state transition for the list selector (host-testable).
/// Returns (`new_cursor`, outcome): outcome None = keep waiting,
/// Some(Some(i)) = picked, Some(None) = cancelled.
pub fn select_step(cursor: usize, n: usize, code: u16) -> (usize, Option<Option<usize>>) {
    match code {
        103 => (cursor.saturating_sub(1), None),
        108 => ((cursor + 1).min(n.saturating_sub(1)), None),
        KEY_ENTER => (cursor, Some(Some(cursor))),
        KEY_ESC => (cursor, Some(None)),
        _ => (cursor, None),
    }
}

/// Modal arrow-key list picker.  Returns the chosen index, or `None` on
/// ESC / timeout / no-display.
pub fn select(title: &str, options: &[&str]) -> Option<usize> {
    if !display_active() || options.is_empty() {
        return None;
    }
    let (_w, h) = vga::display_resolution();
    let mut cursor = 0usize;

    let render = |cursor: usize| {
        draw_panel_frame(title);
        let mut y = 72usize;
        for (i, opt) in options.iter().enumerate() {
            let (fg, marker) = if i == cursor {
                (ACCENT, "> ")
            } else {
                (TEXT, "  ")
            };
            let mut row = String::from(marker);
            row.push_str(opt);
            font::draw_str_scaled(32, y, &row, fg, None, 2);
            y += 30;
        }
        font::draw_str_scaled(
            24,
            h.saturating_sub(28),
            "UP/DOWN move   ENTER select   ESC cancel",
            HINT,
            None,
            1,
        );
        vga::end_frame();
    };

    render(cursor);
    // Mirror the menu to the serial console so an operator on the terminal can
    // drive it too (the form draws on the display + reads the virtio keyboard,
    // but console keystrokes go to the UART, not the display).
    console_menu(title, options);

    let mut console = crate::drivers::uart::Uart::new();
    let mut esc: u8 = 0; // 0 none, 1 saw ESC, 2 saw ESC[
    let deadline = now_ticks().saturating_add(timeout_ticks(120));
    let mut carried = CarriedKeys::at_open();
    loop {
        // 2026-09-29 (SVC / python-runtime-gui-02): a focused GUI used to take
        // SSH and every medical listener offline for its whole lifetime.
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::GuiEventLoop);
        // Display keyboard.
        virtio_input::poll_all_foreground_gui();
        carried.refresh();
        while let Some(ev) = virtio_input::pop_key_event() {
            if !ev.pressed || carried.swallows(ev.code) {
                continue;
            }
            let (next, outcome) = select_step(cursor, options.len(), ev.code);
            if next != cursor {
                cursor = next;
                render(cursor);
            }
            if let Some(result) = outcome {
                return result;
            }
        }
        // Serial console: number = direct pick, arrows / j,k = move, ENTER =
        // select, q / Ctrl-C = cancel.
        while let Some(b) = console.read_byte_nonblocking() {
            match esc {
                1 => esc = if b == b'[' { 2 } else { 0 },
                2 => {
                    esc = 0;
                    match b {
                        b'A' if cursor > 0 => {
                            cursor -= 1;
                            render(cursor);
                        }
                        b'B' if cursor + 1 < options.len() => {
                            cursor += 1;
                            render(cursor);
                        }
                        _ => {}
                    }
                }
                _ => match b {
                    0x1b => esc = 1,
                    b'\r' | b'\n' => return Some(cursor),
                    b'k' | b'w' if cursor > 0 => {
                        cursor -= 1;
                        render(cursor);
                    }
                    b'j' | b's' if cursor + 1 < options.len() => {
                        cursor += 1;
                        render(cursor);
                    }
                    b'q' | 0x03 => return None,
                    b'1'..=b'9' => {
                        let idx = (b - b'1') as usize;
                        if idx < options.len() {
                            return Some(idx);
                        }
                    }
                    _ => {}
                },
            }
        }
        if now_ticks() >= deadline {
            return None;
        }
    }
}

/// Echo a picker's options to the serial console (numbered) so a terminal
/// operator can drive a display form without the QEMU graphics window.
fn console_menu(title: &str, options: &[&str]) {
    let mut u = Uart::new();
    u.write_line("");
    u.write_line(title);
    for (i, opt) in options.iter().enumerate() {
        let mut line = String::from("  ");
        if i < 9 {
            line.push((b'1' + i as u8) as char);
            line.push_str(") ");
        } else {
            line.push_str(" - ");
        }
        line.push_str(opt);
        u.write_line(&line);
    }
    u.write_line("  (type a number, or use arrows+ENTER on the display; q cancels)");
}

/// One field in a [`form`].
pub enum FieldKind<'a> {
    Text,
    Choice(&'a [&'a str]),
}

/// Specification for a single field in a [`form`].
pub struct FieldSpec<'a> {
    pub label: &'a str,
    pub kind: FieldKind<'a>,
}

/// Collect a multi-field form by composing `ask_gui` (text rows) and `select`
/// (choice rows).  Returns one `String` per field (choice rows return the chosen
/// option text), or `None` if any field is cancelled / times out.
pub fn form(title: &str, fields: &[FieldSpec]) -> Option<alloc::vec::Vec<String>> {
    if !display_active() {
        return None;
    }
    let mut out = alloc::vec::Vec::with_capacity(fields.len());
    for f in fields {
        let mut heading = String::from(title);
        heading.push_str(" - ");
        heading.push_str(f.label);
        match &f.kind {
            FieldKind::Text => {
                let v = ask_gui(&heading)?;
                out.push(v);
            }
            FieldKind::Choice(opts) => {
                let idx = select(&heading, opts)?;
                out.push(String::from(opts[idx]));
            }
        }
    }
    Some(out)
}

/// Return the display to the start logo screen when an on-screen agent panel
/// (Refine picker, form, chooser) closes, rather than a stale panel frame.
/// 2026-11-04 (operator): this used to draw its own "`NexusAI` OS" text splash
/// ("GUI session closed"), which is not the start logo screen the boot and
/// every GUI-exit path show; it now draws that logo
/// (`vga::show_boot_logo_still`, the last frame of the boot animation).
///
/// IMPORTANT: call this WHILE still inside the foreground GUI session (before
/// `end_foreground_gui_session`).  Drawing after the session ends targets an
/// un-owned display and does not render.
pub fn show_logo_screen() {
    if !display_active() {
        return;
    }
    vga::show_boot_logo_still();
}

/// Convert a seconds budget to `cntvct_el0` ticks via the counter frequency,
/// with a sane fallback so a missing/abnormal rate can never make the timeout
/// ~0 or absurdly huge.
fn timeout_ticks(seconds: u64) -> u64 {
    let hz = crate::arch::aarch64::counter_frequency_hz();
    if hz == 0 {
        // ~24 MHz is the typical AArch64 generic-timer frequency.
        return seconds.saturating_mul(24_000_000);
    }
    seconds.saturating_mul(hz)
}

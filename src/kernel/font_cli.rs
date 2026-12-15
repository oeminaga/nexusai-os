//! `font` console verb (2026-11-28): the operator face of the font library.
//!
//!   font list                       families the GUI can draw with (* = UI font)
//!   font info <family>              weights, sizes, where the packs come from
//!   font license <family>           the licence text the pack ships under
//!   font sample <family>            specimen on the display
//!   font install <path>             validate a .nxf pack and add it to /system/fonts
//!   font remove <family>            delete that family's pack files
//!   font default <family|builtin>   the UI font (NXUI windows, window titles)
//!
//! `install`, `remove` and `default` are configuration changes: each writes
//! a `CONFIG_CHANGE` audit row (resource `font`; SOC 2 CC8.1, ISO 27001
//! A.8.32) and is refused for agent-originated scripts — like the device
//! settings, the look of the display is changed by a person.  Packs are not
//! signed: they are data read by the bounded parser in `font_pack.rs`, the
//! only writer of `/system/fonts` is `font_lib::install` after a full
//! validation, and the install is on the audit chain.
//!
//! The UI font choice persists in `/etc/font.conf` (kernel-written, one
//! line).  It is deliberately NOT a `medical config` key: that store and its
//! settings window carry clinically reviewed display options, and the font
//! library does not change any screen with a medical widget.
//! Spec: docs/superpowers/specs/2026-11-28-font-library-design.md

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

use crate::drivers::uart::Uart;
use crate::drivers::vga;
use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG, CHAIN_HASH_BYTES};
use crate::kernel::font_lib::{self, InstallError, BUILTIN_NAME};
use crate::kernel::font_pack;
use crate::kernel::font_text;
use crate::kernel::{crypto, font, fs};

const CONF_PATH: &str = "/etc/font.conf";
const USAGE: &str =
    "font: usage font list | info <family> | license <family> | sample <family> | install <path> | remove <family> | default <family|builtin> | smooth [on|off]";

fn log_audit(result: AuditResult, what: &str) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action: AuditAction::ConfigChange,
        resource: "font",
        result,
        data_hash: crypto::crc32(what.as_bytes()),
        prev_entry_hash: [0u8; CHAIN_HASH_BYTES],
    });
    // The hash chain (LOG-003) and `log show event`'s structured tail are
    // separate sinks; the structured one carries the readable label
    // (`install inter-bold`, `default builtin -> inter`, `install FP05`).
    let outcome = match result {
        AuditResult::Success => crate::kernel::logging::LogOutcome::Success,
        AuditResult::Failure => crate::kernel::logging::LogOutcome::Failure,
        AuditResult::Denied => crate::kernel::logging::LogOutcome::Denied,
    };
    crate::kernel::logging::log_security(
        u64::from(crate::kernel::audit::current_tick()),
        "font",
        "config-change",
        "font",
        outcome,
        what,
    );
}

/// Boot hook, after the filesystem is up: build the registry and apply the
/// UI font (the saved choice, else the preferred family).  Returns a status note when the persisted family is
/// gone (said once here, never per draw).
pub fn boot_init() -> Option<String> {
    font_lib::init();
    let mut buf = [0u8; 64];
    let persisted = fs::read_file_path(CONF_PATH, &mut buf)
        .ok()
        .and_then(|n| core::str::from_utf8(&buf[..n]).ok())
        .map(str::trim);
    // No saved choice = the preferred family when the image carries it
    // (owner decision 2026-11-28); `font default builtin` is a saved choice.
    let chosen = font_text::initial_default(persisted, font_lib::has_family);
    font_lib::set_ui_family(chosen);
    match persisted {
        Some(saved) if !saved.is_empty() && saved != chosen => {
            Some(format!("font: '{saved}' not found, using {chosen}"))
        }
        _ => None,
    }
}

fn persist_default(name: &str) -> bool {
    if !matches!(fs::resolve_path("/etc"), Ok(Some(_))) {
        let _ = fs::create_dir_path("/etc");
    }
    let mut line = String::from(name);
    line.push('\n');
    fs::upsert_file_path(CONF_PATH, line.as_bytes()).is_ok()
}

fn sizes_text(sizes: &[u8]) -> String {
    let mut s = String::new();
    for (i, h) in sizes.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        let _ = write!(s, "{h}");
    }
    s
}

fn source_text(info: &font_lib::FamilyInfo) -> &'static str {
    match (info.file, info.embedded) {
        (true, true) => "file (overrides built-in)",
        (true, false) => "file",
        _ => "built-in",
    }
}

fn list(uart: &mut Uart) {
    let ui = font_lib::family_of(font_lib::ui_face());
    let mark = |name: &str| if name == ui { '*' } else { ' ' };
    uart.write_line(&format!(
        "{} {BUILTIN_NAME}  ({})",
        mark(BUILTIN_NAME),
        font::FONT_NAME
    ));
    for info in font_lib::list() {
        let weights = match (info.regular, info.bold) {
            (true, true) => "regular+bold",
            (false, true) => "bold",
            _ => "regular",
        };
        uart.write_line(&format!(
            "{} {}  {weights}  {}  sizes {}",
            mark(&info.name),
            info.name,
            source_text(&info),
            sizes_text(&info.sizes),
        ));
    }
    uart.write_line(&format!(
        "font: {} of {} pack files in {}",
        font_lib::file_pack_count(),
        font_lib::MAX_FILE_PACKS,
        font_lib::FONT_DIR
    ));
}

fn info(uart: &mut Uart, family: &str) {
    if family == BUILTIN_NAME {
        uart.write_line(&format!(
            "font: {BUILTIN_NAME} = {}, fixed 8-px cells, any integer scale",
            font::FONT_NAME
        ));
        return;
    }
    let Some(info) = font_lib::list().into_iter().find(|f| f.name == family) else {
        uart.write_line(&format!("font: no family '{family}'"));
        return;
    };
    uart.write_line(&format!("family:  {}", info.name));
    uart.write_line(&format!(
        "weights: {}{}",
        if info.regular { "regular " } else { "" },
        if info.bold {
            "bold"
        } else {
            "(bold is emboldened regular)"
        }
    ));
    uart.write_line(&format!("source:  {}", source_text(&info)));
    uart.write_line(&format!(
        "sizes:   {} px line boxes (text scale = box / 16)",
        sizes_text(&info.sizes)
    ));
}

/// `font license <family>`: the licence a pack is distributed under.  The
/// SIL OFL requires its text to accompany the font; for the family built
/// into the image this is the only place the device can carry it.
fn license(uart: &mut Uart, family: &str) {
    if let Some(text) = font_lib::embedded_license(family) {
        for line in text.lines() {
            uart.write_line(line);
        }
    } else if font_lib::has_family(family) {
        uart.write_line(&format!(
            "font: {family} is a file pack; its licence text is the OFL-*.txt staged next to it in {}",
            font_lib::FONT_DIR
        ));
    } else if family == BUILTIN_NAME {
        uart.write_line("font: builtin (Edge Neo) is part of the kernel, GPL-2.0");
    } else {
        uart.write_line(&format!("font: no family '{family}'"));
    }
}

fn install(uart: &mut Uart, path: &str) {
    if !crate::kernel::fs_acl::read_allowed(path) {
        uart.write_line("font: install: reading that path is not allowed (fs acl)");
        return;
    }
    let Ok((fs::NodeType::File, size)) = fs::stat_path(path) else {
        uart.write_line(&format!("font: install: no file '{path}'"));
        return;
    };
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    if size > font_pack::MAX_PACK_BYTES {
        uart.write_line("font: refused FP04");
        log_audit(AuditResult::Failure, "install FP04");
        return;
    }
    let mut data: Vec<u8> = alloc::vec![0u8; size];
    let Ok(n) = fs::read_file_path(path, &mut data) else {
        uart.write_line("font: install: read failed");
        return;
    };
    data.truncate(n);
    match font_lib::install(&data) {
        Ok((family, bold)) => {
            let what = format!("install {family}-{}", font_pack::weight_name(bold));
            log_audit(AuditResult::Success, &what);
            uart.write_line(&format!(
                "font: installed {family} {} ({n} bytes)",
                font_pack::weight_name(bold)
            ));
        }
        Err(InstallError::Refused(code)) => {
            log_audit(AuditResult::Failure, &format!("install {code}"));
            uart.write_line(&format!("font: refused {code}"));
        }
        Err(InstallError::Full) => {
            log_audit(AuditResult::Failure, "install full");
            uart.write_line(&format!(
                "font: library full ({})",
                font_lib::MAX_FILE_PACKS
            ));
        }
        Err(InstallError::Write) => {
            log_audit(AuditResult::Failure, "install write");
            uart.write_line("font: install: could not write to /system/fonts (storage)");
        }
    }
}

fn remove(uart: &mut Uart, family: &str) {
    if family == BUILTIN_NAME {
        uart.write_line("font: builtin cannot be removed");
        return;
    }
    if !font_pack::valid_family(family.as_bytes()) {
        uart.write_line("font: not a family name (a-z, 0-9, -)");
        return;
    }
    let was_default = font_lib::family_of(font_lib::ui_face());
    let removed = font_lib::remove_files(family);
    if removed == 0 {
        if font_lib::has_embedded(family) {
            uart.write_line(&format!("font: {family} is built in"));
        } else {
            uart.write_line(&format!("font: no family '{family}'"));
        }
        return;
    }
    log_audit(AuditResult::Success, &format!("remove {family}"));
    uart.write_line(&format!("font: removed {family} ({removed} pack file(s))"));
    if font_lib::has_embedded(family) {
        uart.write_line(&format!("font: {family} now uses the built-in pack"));
    }
    let now = font_text::default_after_remove(&was_default, family, font_lib::has_family(family));
    if now == was_default {
        // `rescan` reset the UI face if the family vanished; re-assert it.
        font_lib::set_ui_family(now);
    } else {
        font_lib::set_ui_family(now);
        persist_default(now);
        log_audit(
            AuditResult::Success,
            &format!("default {was_default} -> {now}"),
        );
        uart.write_line(&format!("font: default is now {now}"));
    }
}

fn set_default(uart: &mut Uart, family: &str) {
    let old = font_lib::family_of(font_lib::ui_face());
    if !font_lib::set_ui_family(family) {
        uart.write_line(&format!("font: no family '{family}' (see font list)"));
        return;
    }
    log_audit(AuditResult::Success, &format!("default {old} -> {family}"));
    if persist_default(family) {
        uart.write_line(&format!("font: default = {family}"));
    } else {
        uart.write_line(&format!(
            "font: default = {family} for this session (could not save: storage)"
        ));
    }
    uart.write_line("font: applies the next time a window is drawn");
}

const LIGHT: u32 = 0xFFFF_FFFF;
const DARK: u32 = 0xFF10_1418;
const GRAY: u32 = 0xFF60_6060;

/// Draw the specimen for `family` on the display.  `false` when there is no
/// display mode (headless).
fn draw_sample(family: &str) -> bool {
    let st = vga::status();
    let (sw, sh) = (st.mode_width, st.mode_height);
    if sw == 0 || sh == 0 {
        return false;
    }
    let face = font_lib::face(family);
    vga::begin_frame();
    vga::clear(LIGHT);
    let x = 32;
    let mut y = 24;
    font::draw_text(face, true, x, y, family, DARK, None, 4);
    y += font::CHAR_H * 4 + 16;
    let lines = [
        "The quick brown fox jumps over the lazy dog",
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ  abcdefghijklmnopqrstuvwxyz",
        "0123456789  12:34  98.6  1,250.00  (+/-)  50%  a@b.org",
    ];
    for scale in [3usize, 2, 1] {
        for (i, line) in lines.iter().enumerate() {
            if y + font::CHAR_H * scale > sh.saturating_sub(font::CHAR_H * 2 + 24) {
                break;
            }
            font::draw_text(face, i == 0 && scale == 2, x, y, line, DARK, None, scale);
            y += font::CHAR_H * scale + 6 * scale;
        }
        y += 8;
    }
    let hint = "press any key to close";
    let hw = font::str_width(hint, 2);
    font::draw_str_scaled(
        sw.saturating_sub(hw) / 2,
        sh.saturating_sub(font::CHAR_H * 2 + 12),
        hint,
        GRAY,
        Some(LIGHT),
        2,
    );
    vga::end_frame();
    true
}

/// Entry point from `cli.rs`.  Returns `true` when a specimen is on the
/// display and the caller should hold it until a key (the wait loop lives in
/// `cli.rs` with the other blocking GUI loops).
pub fn handle(args: &[u8], uart: &mut Uart) -> bool {
    let Ok(text) = core::str::from_utf8(args) else {
        uart.write_line(USAGE);
        return false;
    };
    let toks: Vec<&str> = text.split_ascii_whitespace().collect();
    let (verb, arg) = (toks.first().copied().unwrap_or(""), toks.get(1).copied());
    if toks.len() > 2 {
        uart.write_line(USAGE);
        return false;
    }
    let changes = matches!(verb, "install" | "remove" | "default");
    if changes && crate::kernel::python::script_origin_is_agent() {
        uart.write_line("font: denied: fonts are changed by the operator, never by an agent");
        return false;
    }
    match (verb, arg) {
        ("list", None) => list(uart),
        ("info", Some(f)) => info(uart, f),
        ("install", Some(p)) => install(uart, p),
        ("remove", Some(f)) => remove(uart, f),
        ("default", Some(f)) => set_default(uart, f),
        ("license", Some(f)) => license(uart, f),
        // Enlarged builtin text: sharp outline fill (default) or the older
        // bilinear enlargement.  RAM-only A/B switch, back to on at boot; it
        // changes how glyphs are drawn, never what is shown or its size.
        ("smooth", None) => uart.write_line(if crate::kernel::font::smooth_enabled() {
            "font: smooth on (enlarged builtin text uses sharp outlines)"
        } else {
            "font: smooth off (enlarged builtin text uses bilinear enlargement)"
        }),
        ("smooth", Some(v @ ("on" | "off"))) => {
            crate::kernel::font::set_smooth(v == "on");
            uart.write_line(&format!(
                "font: smooth {v} (until reboot; redraw to see it)"
            ));
        }
        ("sample", Some(f)) => {
            if f != BUILTIN_NAME && !font_lib::has_family(f) {
                uart.write_line(&format!("font: no family '{f}'"));
            } else if draw_sample(f) {
                uart.write_line("font: specimen on the display — press any key to close");
                return true;
            } else {
                uart.write_line("font: no display");
            }
        }
        _ => uart.write_line(USAGE),
    }
    false
}

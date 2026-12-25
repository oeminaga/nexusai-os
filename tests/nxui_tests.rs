//! Host tests for the NXUI GUI language core (2026-11-03): the parser and
//! validator in src/kernel/ui_markup.rs and the layout engine in
//! src/kernel/ui_layout.rs.  Both are pure alloc-only leaves, `#[path]`-mounted
//! here exactly like tests/hid_digitizer_tests.rs mounts usb_hid.rs — no kernel
//! image is needed.  A crate of its own (not kernel_unit_tests.rs) so the
//! language can grow without touching that 68k-line file.
//! Spec: docs/superpowers/specs/2026-11-03-nxui-gui-engine-design.md.

extern crate alloc;

// Both leaves carry `#![allow(dead_code)]` until phase 2 wires them.
#[path = "../src/kernel/ui_markup.rs"]
mod ui_markup;

#[path = "../src/kernel/pointer_idle.rs"]
mod pointer_idle;
#[path = "../src/kernel/ui_layout.rs"]
mod ui_layout;
// ui_layout measures display widths through its sibling leaf (2026-11-27).
#[path = "../src/kernel/unicode_width.rs"]
#[allow(dead_code)]
mod unicode_width;
// The REAL indicator / alarm-limit texts the chrome places.
#[path = "../src/kernel/persistence_policy.rs"]
#[allow(dead_code)]
mod persistence_policy;

// The `view3d` pixel record, atlas and colour definition (2026-12-13);
// mounted before `ui_view3d`, which reaches it as `super::view3d_shade`.
#[path = "../src/kernel/view3d_shade.rs"]
mod view3d_shade;

// The `view3d` widget core (2026-11-28): meshes + span rasterizer.
#[path = "../src/kernel/ui_view3d.rs"]
mod ui_view3d;

// The `camera` widget's frame store (2026-11-30).
#[path = "../src/kernel/ui_frame.rs"]
mod ui_frame;

// Drawings over a `camera` picture (2026-12-18).
#[path = "../src/kernel/ui_overlay.rs"]
mod ui_overlay;

#[path = "../src/kernel/ui_runtime.rs"]
mod ui_runtime;

#[path = "../src/kernel/nxui_script.rs"]
mod nxui_script;

use ui_markup::{list_items, parse, slug, valid_fs_path, Handler, Kind};

/// The error a document must fail with, as `(line, code)`.
fn code(src: &str) -> (u32, &'static str) {
    match parse(src) {
        Ok(_) => panic!("expected an error for {src:?}"),
        Err(e) => (e.line, e.code),
    }
}

const VITALS: &str =
    "window \"Vitals\"\n  input \"Pulse\"\n  row\n    button \"Save\"\n    button \"Cancel\"\n";

// ── Task 1: line parser and tree ────────────────────────────────────────────

#[test]
fn parses_tree_shape() {
    let doc = parse(VITALS).expect("vitals parses");
    let kinds: Vec<Kind> = doc.nodes.iter().map(|n| n.kind).collect();
    assert_eq!(
        kinds,
        [
            Kind::Window,
            Kind::Input,
            Kind::Row,
            Kind::Button,
            Kind::Button
        ]
    );
    assert_eq!(doc.nodes[0].text, "Vitals");
    assert_eq!(doc.nodes[0].children, [1, 2]);
    assert_eq!(doc.nodes[2].children, [3, 4]);
    assert_eq!(doc.nodes[3].line, 4);
    assert_eq!(doc.nodes[3].depth, 2);
}

#[test]
fn string_escapes_and_attrs() {
    let doc = parse("window \"a \\\"q\\\" \\\\ b\" size=l").expect("parses");
    assert_eq!(doc.nodes[0].text, "a \"q\" \\ b");
    assert_eq!(doc.nodes[0].attr("size"), Some("l"));
    let doc = parse("window\n  label \"x\" accent=\"blue\"").expect("parses");
    assert_eq!(doc.nodes[1].attr("accent"), Some("blue"));
}

#[test]
fn comments_blank_lines_and_crlf_are_ignored() {
    let plain = parse(VITALS).expect("plain");
    let noisy = "// header comment\r\nwindow \"Vitals\"\r\n\r\n  // a note\r\n  input \"Pulse\"\r\n  row\r\n\r\n    button \"Save\"\r\n    button \"Cancel\"\r\n";
    let noisy = parse(noisy).expect("noisy");
    assert_eq!(plain.nodes.len(), noisy.nodes.len());
    for (a, b) in plain.nodes.iter().zip(noisy.nodes.iter()) {
        assert_eq!(
            (a.kind, &a.text, &a.children),
            (b.kind, &b.text, &b.children)
        );
    }
}

#[test]
fn structural_errors() {
    let cases: &[(&str, (u32, &str))] = &[
        ("", (0, "no-root")),
        ("// only a comment\n", (0, "no-root")),
        ("label", (1, "root-not-window")),
        ("window\nwindow", (2, "multiple-roots")),
        ("window\n\tlabel", (2, "tab-indent")),
        ("window\n   label", (2, "odd-indent")),
        ("window\n    label", (2, "indent-jump")),
        ("window\n  buton", (2, "unknown-type")),
        ("window\n  input #Bad", (2, "bad-id")),
        ("window \"a\" \"b\"", (1, "bad-token")),
        ("window \"abc", (1, "unterminated-string")),
        ("window \"a\\nb\"", (1, "bad-escape")),
        ("window \"{{title}}\"", (1, "placeholder")),
        ("window\n  row\n    window", (3, "window-not-root")),
    ];
    for (src, want) in cases {
        assert_eq!(code(src), *want, "source {src:?}");
    }
    let big = "window\n".to_string() + &"  // pad\n".repeat(2048);
    assert!(big.len() > 16384);
    assert_eq!(code(&big), (0, "too-large"));
    let long = format!("window \"{}\"", "a".repeat(510));
    assert!(long.len() > 512);
    assert_eq!(code(&long), (1, "line-too-long"));
    assert_eq!(code("window \"a\u{7}b\"").1, "control-byte");
    assert_eq!(code("window\n  label \"a\u{7f}\"").1, "control-byte");
}

#[test]
fn limits() {
    let mut ok = String::from("window\n");
    for _ in 0..127 {
        ok.push_str("  spacer\n");
    }
    assert_eq!(parse(&ok).expect("128 nodes").nodes.len(), 128);
    ok.push_str("  spacer\n");
    assert_eq!(code(&ok), (129, "too-many-nodes"));

    let mut deep = String::from("window\n");
    for level in 1..=8 {
        deep.push_str(&"  ".repeat(level));
        deep.push_str("col\n");
    }
    assert_eq!(parse(&deep).expect("depth 8").nodes.len(), 9);
    deep.push_str(&"  ".repeat(9));
    deep.push_str("col\n");
    assert_eq!(code(&deep), (10, "too-deep"));
}

#[test]
fn never_panics_on_garbage() {
    let corpus = "window \"t\" a=b\n  row #r\n    button \"é\\\"\" on=save:/var/x.txt\n  {{x}} = \"\n\t# ## \"\"\" ===\n  input \"🙂\" max=\"\n    \u{7}col\n";
    let mut src = String::new();
    while src.len() < 300 {
        src.push_str(corpus);
    }
    for end in 0..=src.len() {
        if src.is_char_boundary(end) {
            let _ = parse(&src[..end]);
        }
    }
}

#[test]
fn trailing_space_ok_spaced_equals_rejected() {
    let doc = parse("window \"T\"   \n  button \"Save\" \n").expect("trailing spaces");
    assert_eq!(doc.nodes[1].text, "Save");
    assert_eq!(code("window\n  input \"a\" max = 4"), (2, "bad-token"));
}

#[test]
fn multi_level_dedent_reparents() {
    let doc = parse("window\n  row\n    button \"a\"\n  label \"b\"").expect("parses");
    assert_eq!(doc.nodes[0].children, [1, 3]);
    assert_eq!(doc.nodes[1].children, [2]);
    assert!(doc.nodes[3].children.is_empty());
}

// ── Task 2: schema validation, ids and handlers ─────────────────────────────

/// `window` + the given child lines, each indented one level.
fn win(children: &[&str]) -> String {
    let mut s = String::from("window\n");
    for c in children {
        s.push_str("  ");
        s.push_str(c);
        s.push('\n');
    }
    s
}

fn ok(children: &[&str]) {
    let src = win(children);
    if let Err(e) = parse(&src) {
        panic!("expected {src:?} to parse, got {}", e.message());
    }
}

fn bad(children: &[&str], want: &str) {
    let src = win(children);
    assert_eq!(code(&src).1, want, "source {src:?}");
}

#[test]
fn slug_rules() {
    assert_eq!(slug("Save"), "save");
    assert_eq!(slug("Blood  Pressure!"), "blood_pressure");
    assert_eq!(slug("2nd dose"), "n2nd_dose");
    assert_eq!(slug("Größe"), "gr_e");
    assert_eq!(slug("!!!"), "");
    let long = slug("Systolic blood pressure reading (mmHg)");
    assert!(long.len() <= 24 && !long.ends_with('_'), "{long}");
    assert!(ui_markup::valid_ident_id(&long));
}

#[test]
fn ids_from_text_and_uniqueness() {
    let doc = parse(&win(&[
        "input \"Pulse\"",
        "button \"Save\"",
        "label \"Save\"",
    ]))
    .unwrap();
    assert_eq!(doc.find("pulse"), Some(1));
    assert_eq!(doc.find("save"), Some(2));
    assert_eq!(doc.nodes[3].id, "");
    assert_eq!(
        code(&win(&["button \"Save\"", "button \"Save\""])),
        (3, "duplicate-id")
    );
    assert_eq!(code(&win(&["button \"!!\""])), (2, "needs-id"));
    ok(&["button #ok \"!!\""]);
    // An explicit id on a label still participates in uniqueness.
    assert_eq!(
        code(&win(&["label #status", "button \"Status\""])),
        (3, "duplicate-id")
    );
}

#[test]
fn handlers() {
    let doc = parse(&win(&[
        "button \"Save\" on=save:/var/v.txt",
        "button \"Go\"",
        "button \"Bye\" on=quit",
        "button \"Wipe\" on=clear",
        "button \"Log\" on=append:/rec/log.txt",
        "label \"x\"",
        "input \"Name\"",
    ]))
    .unwrap();
    assert_eq!(doc.handler(1), Some(Handler::Save("/var/v.txt")));
    assert_eq!(doc.handler(2), Some(Handler::Python("go")));
    assert_eq!(doc.handler(3), Some(Handler::Quit));
    assert_eq!(doc.handler(4), Some(Handler::Clear));
    assert_eq!(doc.handler(5), Some(Handler::Append("/rec/log.txt")));
    assert_eq!(doc.handler(6), None);
    // Inputs fire only when an `on=` is given.
    assert_eq!(doc.handler(7), None);
    bad(&["button \"S\" on=save:/etc/x.txt"], "bad-path");
    bad(&["button \"S\" on=save:/VAR/x.txt"], "bad-path");
    bad(&["button \"S\" on=save:/var/x.TXT"], "bad-path");
    bad(&["button \"S\" on=save:/var/../etc/x.txt"], "bad-path");
    bad(&["button \"S\" on=Bad-Name"], "bad-handler");
    bad(&["canvas #c h=100 on=quit"], "bad-handler");
    ok(&["canvas #c h=100 on=paint"]);
    bad(&["label \"x\" on=go"], "unknown-attr");
}

#[test]
fn medconfig_handlers_parse() {
    // Settings Task 5 (2026-11-06): the settings window's builtins take no
    // argument and are not Python handler names.
    let doc = parse(&win(&[
        "button \"Save\" on=medconfig",
        "button \"Reset limit\" on=medreset",
        "button \"Plain\"",
    ]))
    .unwrap();
    assert_eq!(doc.handler(1), Some(Handler::MedConfig));
    assert_eq!(doc.handler(2), Some(Handler::MedReset));
    assert_eq!(doc.handler(3), Some(Handler::Python("plain")));
    // A builtin with an argument, or on a widget that cannot fire it, is an error.
    bad(&["button \"S\" on=medconfig:x"], "bad-handler");
    bad(&["button \"S\" on=medreset:/var/x.txt"], "bad-handler");
    bad(&["label \"x\" on=medconfig"], "unknown-attr");
    bad(&["canvas #c h=100 on=medconfig"], "bad-handler");
}

/// The USB sign-in window asset (2026-11-16, plan 3 Task 6), embedded by
/// `usb_share_ui::DOC`: it passes validation, the password is masked and the
/// buttons resolve to the native actions (never Python handlers).
const USB_SHARE_DOC: &str = include_str!("../assets/usb/usb_share.nxui");

#[test]
fn usb_share_doc_parses() {
    let doc = parse(USB_SHARE_DOC).unwrap_or_else(|e| panic!("usb_share.nxui: {}", e.message()));
    for id in [
        "user",
        "password",
        "code",
        "status",
        "passphrase",
        "counter",
        "badge",
    ] {
        assert!(doc.find(id).is_some(), "no #{id}");
    }
    let pw = doc.find("password").unwrap();
    assert_eq!(doc.nodes[pw].kind, Kind::Input);
    assert_eq!(doc.nodes[pw].attr("kind"), Some("password"));
    let button = |label: &str| {
        doc.nodes
            .iter()
            .position(|n| n.kind == Kind::Button && n.text == label)
            .unwrap_or_else(|| panic!("no {label} button"))
    };
    assert_eq!(doc.handler(button("Sign in")), Some(Handler::UsbSignIn));
    assert_eq!(doc.handler(button("Stop")), Some(Handler::UsbStop));
    assert_eq!(doc.handler(button("Close")), Some(Handler::Quit));
    assert_eq!(
        doc.handler(doc.find("code").unwrap()),
        Some(Handler::UsbSignIn)
    );
    // The builtins take no argument and fire only from click-like widgets.
    bad(&["button \"S\" on=usbsignin:x"], "bad-handler");
    bad(&["label \"x\" on=usbstop"], "unknown-attr");
    bad(&["canvas #c h=100 on=usbsignin"], "bad-handler");
}

#[test]
fn attribute_table() {
    // Theme tokens on every kind.
    ok(&["label \"a\" size=s accent=green"]);
    bad(&["label \"a\" accent=pink"], "bad-value");
    bad(&["label \"a\" size=xl"], "bad-value");
    // gap on containers only.
    ok(&["row gap=0", "col gap=64"]);
    bad(&["row gap=65"], "bad-value");
    bad(&["label \"a\" gap=4"], "unknown-attr");
    // input
    ok(&["input \"a\" kind=number max=512 value=\"12\""]);
    bad(&["input \"a\" kind=date"], "bad-value");
    bad(&["input \"a\" max=0"], "bad-value");
    bad(&["input \"a\" colour=red"], "unknown-attr");
    bad(&["input \"a\" max=4 max=5"], "duplicate-attr");
    // textarea value cap is 512, not 64.
    let ok512 = format!("textarea \"n\" rows=20 value=\"{}\"", "x".repeat(440));
    ok(&[&ok512]);
    bad(&["textarea \"n\" rows=21"], "bad-value");
    // toggle/check
    ok(&["toggle \"Wi-Fi\" value=on", "check \"Done\" value=off"]);
    bad(&["toggle \"Wi-Fi\" value=yes"], "bad-value");
    // select
    ok(&["select #u \"Unit\" options=\"C,F\" value=F"]);
    bad(&["select #u \"Unit\""], "missing-attr");
    bad(&["select #u options=\"C,F\" value=K"], "bad-value");
    bad(&["select #u options=\"a,b,c,d,e,f,g,h,i\""], "bad-value");
    bad(&["select #u options=\"a,,b\""], "bad-value");
    // table
    ok(&["table #t cols=\"Time,Pulse\" rows=10"]);
    bad(&["table #t"], "missing-attr");
    // list
    ok(&["list #l src=/var/log.txt rows=6"]);
    bad(&["list #l src=/var/../etc/a.txt"], "bad-path");
    // progress
    ok(&["progress \"Load\" value=100"]);
    bad(&["progress \"Load\" value=101"], "bad-value");
    // gauge/metric
    ok(&["gauge \"Pulse\" unit=bpm min=-5 max=200 warn=120 value=70"]);
    ok(&["metric \"Temp\" unit=\"°C\""]);
    bad(&["gauge #g min=5 max=5"], "bad-value");
    bad(&["metric #m value=100000"], "bad-value");
    bad(&["metric #m unit=millimeters"], "text-too-long");
    // grid
    ok(&["grid cols=8"]);
    bad(&["grid"], "missing-attr");
    bad(&["grid cols=9"], "bad-value");
    // clock/timer
    ok(&["clock interval=100", "timer \"Rest\" seconds=86400"]);
    ok(&[
        "progress #a seconds=1",
        "progress #b value=50 seconds=86400",
    ]);
    ok(&["timer #a mode=up", "timer #b mode=down seconds=3"]);
    bad(&["timer #a mode=sideways"], "bad-value");
    bad(&["progress #a seconds=0"], "bad-value");
    bad(&["progress #a seconds=86401"], "bad-value");
    bad(&["clock interval=99"], "bad-value");
    bad(&["timer \"Rest\" seconds=0"], "bad-value");
    // canvas
    bad(&["canvas #c"], "missing-attr");
    bad(&["canvas #c h=15"], "bad-value");
    // STRING cap
    let long = format!("label \"{}\"", "a".repeat(65));
    bad(&[&long], "text-too-long");
}

#[test]
fn textarea_value_cap_is_512_bytes() {
    // 512 is above the 512-byte LINE cap once the rest of the line is added,
    // so the value cap is exercised just under the line cap.
    let at = format!("textarea #n value=\"{}\"", "x".repeat(480));
    ok(&[&at]);
    const { assert!(ui_markup::MAX_TEXTAREA_BYTES == 512) };
}

#[test]
fn leaf_children_rejected() {
    assert_eq!(
        code("window\n  button \"a\"\n    label \"b\""),
        (3, "leaf-has-children")
    );
    ok(&["panel \"P\"", "  label \"b\""]);
}

#[test]
fn non_ascii_text_parses_and_caps_count_bytes() {
    ok(&["label \"Größe 体温 🙂\""]);
    let at_cap = format!("label \"{}\"", "é".repeat(32)); // 64 bytes
    ok(&[&at_cap]);
    let over = format!("label \"{}\"", "é".repeat(33)); // 66 bytes
    let e = parse(&win(&[&over])).unwrap_err();
    assert_eq!(e.code, "text-too-long");
    assert!(e.message().is_char_boundary(e.message().len()));
    assert_eq!(slug("体温"), "");
    bad(&["input \"体温\""], "needs-id");
    ok(&["input #temp \"体温\""]);
}

#[test]
fn helper_contracts() {
    assert!(valid_fs_path("/var/a.txt"));
    assert!(valid_fs_path("/sandbox/x/y.txt"));
    assert!(!valid_fs_path("/var/.txt"));
    assert!(!valid_fs_path("/tmp/a.txt"));
    assert_eq!(list_items(" a , b "), Some(vec!["a", "b"]));
    assert_eq!(list_items(""), None);
    assert_eq!(list_items(&"x,".repeat(8)), None);
}

// ── Task 3: layout ──────────────────────────────────────────────────────────

use ui_layout::{layout, Layout, Metrics, Rect};

const M8: Metrics = Metrics {
    char_w: 8,
    char_h: 8,
};

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect { x, y, w, h }
}

fn lay(src: &str, w: i32, h: i32) -> Layout {
    layout(&parse(src).expect("parses"), w, h, M8)
}

/// `camera full=on` (2026-12-18): the picture's box is the screen and no
/// other node has one; a monitoring window ignores it (alarm bar and footer
/// stay), and `full=off` is an ordinary camera.
#[test]
fn camera_full_takes_the_whole_screen() {
    let src =
        "window \"T\"\n  label \"x\"\n  camera #cam src=live full=on\n  button \"Close\" on=quit\n";
    let doc = parse(src).expect("parses");
    let cam = doc.find("cam").unwrap();
    assert_eq!(ui_layout::full_camera(&doc), Some(cam));
    let l = layout(&doc, 1920, 1080, M8);
    let screen = ui_layout::Rect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1080,
    };
    assert!(!l.overflow);
    for (i, r) in l.rects.iter().enumerate() {
        if i == 0 || i == cam {
            assert_eq!(*r, screen, "node {i}");
        } else {
            assert_eq!(*r, ui_layout::Rect::default(), "node {i}");
        }
    }
    // Taller than the screen without it; still no overflow with it.
    let tall = parse("window\n  camera #cam src=live h=2160 full=on\n").unwrap();
    assert!(!layout(&tall, 1280, 720, M8).overflow);
    let off = parse("window\n  camera #cam src=live full=off\n").unwrap();
    assert_eq!(ui_layout::full_camera(&off), None);
    let med = parse("window\n  alarm_bar\n  camera #cam src=live full=on\n").unwrap();
    assert_eq!(ui_layout::full_camera(&med), None);
    let lm = layout(&med, 1280, 720, M8);
    assert!(lm.rects[med.find("cam").unwrap()].h < 720);
    assert!(parse("window\n  camera full=yes\n").is_err());
}

#[test]
fn vitals_layout_is_pinned() {
    let l = lay(VITALS, 1280, 720);
    assert_eq!(l.rects[0], rect(0, 0, 1280, 720));
    assert_eq!(l.rects[1], rect(16, 56, 1248, 56));
    assert_eq!(l.rects[2], rect(16, 120, 1248, 40));
    assert_eq!(l.rects[3], rect(16, 120, 620, 40));
    assert_eq!(l.rects[4], rect(644, 120, 620, 40));
    assert!(!l.overflow);
}

#[test]
fn row_remainder_goes_to_last_child() {
    // `size=l` on the window: the whole screen width (an ordinary window is
    // capped at MAX_CONTENT_W, see the next test).
    let src = "window size=l\n  row gap=0\n    button \"a\"\n    button \"b\"\n    button \"c\"\n";
    let widths = |l: Layout| [l.rects[2].w, l.rects[3].w, l.rects[4].w];
    assert_eq!(widths(lay(src, 1280, 720)), [416, 416, 416]);
    assert_eq!(widths(lay(src, 1282, 720)), [416, 416, 418]);
    assert_eq!(lay(src, 1282, 720).rects[4].x, 16 + 832);
}

#[test]
fn a_long_label_wraps_and_grows() {
    use ui_layout::wrap_text;
    let m = Metrics {
        char_w: 8,
        char_h: 16,
    };
    // 10 glyphs per line at scale 1.
    assert_eq!(wrap_text("short", 80, 1, m), ["short"]);
    assert_eq!(wrap_text("", 80, 1, m), [""]);
    assert_eq!(
        wrap_text("one two three four", 80, 1, m),
        ["one two", "three four"]
    );
    // A break that lands exactly on a space keeps the whole word.
    assert_eq!(wrap_text("abcdefghij klm", 80, 1, m), ["abcdefghij", "klm"]);
    // A word wider than the line is cut at a character boundary.
    assert_eq!(
        wrap_text("abcdefghijklmno", 80, 1, m),
        ["abcdefghij", "klmno"]
    );
    assert_eq!(wrap_text("äöüäöüäöüäöü", 80, 1, m), ["äöüäöüäöüä", "öü"]);
    // The layout gives the label one text row per line; a label that fits
    // keeps the one-line height it always had.
    let long = "window\n  label \"A sentence that is longer than a 320 pixel window is wide.\"\n  button \"OK\"\n";
    let wide = layout(&parse(long).unwrap(), 1280, 720, m);
    let narrow = layout(&parse(long).unwrap(), 320, 720, m);
    assert_eq!(wide.rects[1].h, 16 * 2 + 8);
    assert!(narrow.rects[1].h > wide.rects[1].h, "{:?}", narrow.rects[1]);
    assert_eq!((narrow.rects[1].h - 8) % 32, 0);
    assert_eq!(narrow.rects[2].y, narrow.rects[1].y + narrow.rects[1].h + 8);
}

#[test]
fn ordinary_window_content_is_capped_and_centred() {
    // Design review 2026-11-27: on a wide panel a plain window keeps a
    // MAX_CONTENT_W column in the middle; a monitoring window and a
    // `size=l` window keep the whole width.
    let plain = "window\n  row gap=0\n    button \"a\"\n    button \"b\"\n";
    let l = lay(plain, 1920, 1080);
    assert_eq!(l.rects[1].w, ui_layout::MAX_CONTENT_W);
    assert_eq!(l.rects[1].x, (1920 - ui_layout::MAX_CONTENT_W) / 2);
    assert_eq!(l.rects[2].x, l.rects[1].x);
    assert_eq!(l.rects[3].x + l.rects[3].w, l.rects[1].x + l.rects[1].w);
    assert_eq!(lay(plain, 1280, 720).rects[1], rect(16, 16, 1248, 40));
    let wide = "window size=l\n  button \"a\"\n";
    assert_eq!(lay(wide, 1920, 1080).rects[1].w, 1920 - 32);
    let med = lay(&medical_wrap("  alarm_bar\n"), 1920, 1080);
    assert_eq!(med.rects[1].w, 1920 - 32);
}

#[test]
fn grid_wraps_row_major() {
    let src = "window\n  grid cols=2\n    button \"a\"\n    button \"b\"\n    button \"c\"\n";
    let l = lay(src, 1280, 720);
    assert_eq!(l.rects[2], rect(16, 16, 620, 40));
    assert_eq!(l.rects[3], rect(644, 16, 620, 40));
    assert_eq!(l.rects[4], rect(16, 16 + 40 + 8, 620, 40));
    assert_eq!(l.rects[1], rect(16, 16, 1248, 88));
}

#[test]
fn overflow_flagged_but_not_inside_scroll() {
    let mut flat = String::from("window\n");
    let mut scrolled = String::from("window\n  scroll\n");
    for i in 0..20 {
        flat.push_str(&format!("  button #b{i}\n"));
        scrolled.push_str(&format!("    button #b{i}\n"));
    }
    assert!(lay(&flat, 1280, 720).overflow);
    let l = lay(&scrolled, 1280, 720);
    assert!(!l.overflow);
    let s = l.rects[1];
    assert!(s.y + s.h <= 720 - 16, "{s:?}");
    // Children keep content coordinates below the viewport.
    assert!(l.rects[21].y > s.y + s.h);
}

#[test]
fn panel_header_and_padding() {
    let l = lay("window\n  panel \"P\"\n    label \"x\"\n", 1280, 720);
    // Header L(2) = 24, then 8 px inner padding.
    assert_eq!(l.rects[2], rect(24, 16 + 24 + 8, 1232, 24));
    assert_eq!(l.rects[1].h, 24 + 8 + 24 + 8);
}

#[test]
fn leaf_heights_follow_size_and_attrs() {
    let src = "window\n  label \"a\" size=s\n  heading \"h\"\n  textarea #t rows=2\n  spacer size=l\n  canvas #c h=100\n  list #l\n";
    let l = lay(src, 1280, 720);
    let hs: Vec<i32> = l.rects[1..].iter().map(|r| r.h).collect();
    // label L(1)=16; heading 8*3+8=32; textarea no caption: 2*24+8=56;
    // spacer l=32; canvas 100; list 6*24=144.
    assert_eq!(hs, [16, 32, 56, 32, 100, 144]);
}

#[test]
fn tiny_screen_never_panics() {
    for (w, h) in [(1, 1), (0, 0), (-5, 3)] {
        let l = lay(VITALS, w, h);
        assert!(l.rects.iter().all(|r| r.w >= 0 && r.h >= 0));
    }
}

// ── Task 4: shared fixture corpus (parity with tools/nxui_check.py) ─────────

#[test]
fn fixture_corpus_matches_expectations() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/nxui");
    let read = |dir: &str| {
        let mut files: Vec<_> = std::fs::read_dir(root.join(dir))
            .expect("fixture dir")
            .map(|e| e.expect("entry").path())
            .filter(|p| p.extension().is_some_and(|x| x == "nxui"))
            .collect();
        files.sort();
        assert!(!files.is_empty(), "no fixtures in {dir}");
        files
    };
    for path in read("valid") {
        let src = std::fs::read_to_string(&path).expect("utf-8 fixture");
        if let Err(e) = parse(&src) {
            panic!("{}: {}", path.display(), e.message());
        }
    }
    for path in read("invalid") {
        let src = std::fs::read_to_string(&path).expect("utf-8 fixture");
        let header = src.lines().next().unwrap_or("");
        let want = header
            .strip_prefix("// expect: ")
            .unwrap_or_else(|| panic!("{}: missing `// expect:` header", path.display()));
        let (line, code) = want.split_once(' ').expect("`<line> <code>`");
        let err = parse(&src)
            .err()
            .unwrap_or_else(|| panic!("{} parsed", path.display()));
        assert_eq!(
            (err.line.to_string().as_str(), err.code),
            (line, code),
            "{}: {}",
            path.display(),
            err.message()
        );
    }
}

// ── Final review: default handler goes through the handler grammar ─────────

#[test]
fn default_handler_resolves_builtin_ids() {
    // `button "Quit"` defaults to its id `quit`, which must mean the builtin
    // (a model writing a Quit button expects the window to close), not a
    // Python function that usually does not exist.
    let doc = parse(&win(&[
        "button \"Quit\"",
        "toggle \"Clear\"",
        "button \"Go\"",
    ]))
    .unwrap();
    assert_eq!(doc.handler(1), Some(Handler::Quit));
    assert_eq!(doc.handler(2), Some(Handler::Clear));
    assert_eq!(doc.handler(3), Some(Handler::Python("go")));
}

// ── Phase 2 Task 1: pure runtime state machine (ui_runtime.rs) ─────────────

mod runtime {
    use super::ui_layout::{layout, Metrics};
    use super::ui_markup::parse;
    use super::ui_runtime::{Action, App, Input, Slots};
    use super::USB_SHARE_DOC;

    const ESC: u16 = 1;
    const BACKSPACE: u16 = 14;
    const TAB: u16 = 15;
    const ENTER: u16 = 28;
    const SPACE: u16 = 57;
    const UP: u16 = 72;
    const LEFT: u16 = 75;
    const RIGHT: u16 = 77;

    // 0 window, 1 pulse, 2 notes, 3 wifi, 4 unit, 5 row, 6 save, 7 go
    const FORM: &str = "window \"F\"\n  input \"Pulse\"\n  textarea #notes rows=2\n  toggle \"Wifi\"\n  select #unit options=\"C,F\"\n  row\n    button \"Save\" on=save:/var/f.txt\n    button \"Go\"\n";

    fn app(src: &str) -> App {
        let doc = parse(src).expect("parses");
        let lay = layout(
            &doc,
            1280,
            720,
            Metrics {
                char_w: 8,
                char_h: 16,
            },
        );
        App::new(doc, lay)
    }

    fn key(code: u16) -> Input {
        Input::Key { code, ch: None }
    }

    fn typed(a: &mut App, text: &str) -> Vec<Action> {
        let mut out = Vec::new();
        for c in text.chars() {
            out.extend(a.feed(Input::Key {
                code: 0,
                ch: Some(c),
            }));
        }
        out
    }

    fn py(event: &'static str, id: &str, handler: &str) -> Action {
        Action::Python {
            event,
            id: id.to_string(),
            handler: handler.to_string(),
        }
    }

    fn center(a: &App, idx: usize) -> Input {
        let r = a.layout().rects[idx];
        Input::Press {
            x: r.x + r.w / 2,
            y: r.y + r.h / 2,
        }
    }

    #[test]
    fn focus_cycles_over_focusables() {
        let mut a = app(FORM);
        assert_eq!(a.focus(), Some(1));
        let mut seen = Vec::new();
        for _ in 0..6 {
            a.feed(key(TAB));
            seen.push(a.focus().unwrap());
        }
        assert_eq!(seen, [2, 3, 4, 6, 7, 1]);
        a.feed(key(UP));
        assert_eq!(a.focus(), Some(7));
    }

    #[test]
    fn typing_backspace_and_enter() {
        let mut a = app(FORM);
        assert!(typed(&mut a, "72").is_empty());
        assert_eq!(a.get("pulse").as_deref(), Some("72"));
        a.feed(key(BACKSPACE));
        assert_eq!(a.get("pulse").as_deref(), Some("7"));
        typed(&mut a, "é");
        a.feed(key(BACKSPACE));
        assert_eq!(a.get("pulse").as_deref(), Some("7"));
        // ENTER on an input without on= moves on, firing nothing.
        assert!(a.feed(key(ENTER)).is_empty());
        assert_eq!(a.focus(), Some(2));
        typed(&mut a, "a");
        a.feed(key(ENTER));
        typed(&mut a, "b");
        assert_eq!(a.get("notes").as_deref(), Some("a\nb"));
    }

    #[test]
    fn input_submit_fires_handler() {
        let mut a = app("window\n  input \"Q\" on=search\n");
        typed(&mut a, "x");
        assert_eq!(a.feed(key(ENTER)), [py("submit", "q", "search")]);
    }

    #[test]
    fn input_caps_and_number_filter() {
        let mut a = app("window\n  input \"N\" kind=number max=3\n");
        typed(&mut a, "1a2-.9");
        assert_eq!(a.get("n").as_deref(), Some("12-"));
        let mut b = app("window\n  input \"T\"\n");
        typed(&mut b, &"x".repeat(80));
        assert_eq!(b.get("t").map(|s| s.len()), Some(64));
    }

    #[test]
    fn button_click_by_key_and_press() {
        let mut a = app(FORM);
        for _ in 0..5 {
            a.feed(key(TAB));
        }
        assert_eq!(a.focus(), Some(7));
        assert_eq!(a.feed(key(ENTER)), [py("click", "go", "go")]);
        a.feed(key(UP));
        assert_eq!(a.feed(key(SPACE)), [Action::Save("/var/f.txt".into())]);
        let press = center(&a, 7);
        assert_eq!(a.feed(press), [py("click", "go", "go")]);
        assert_eq!(a.focus(), Some(7));
        // A press on an input focuses it without firing.
        let press = center(&a, 1);
        assert!(a.feed(press).is_empty());
        assert_eq!(a.focus(), Some(1));
    }

    #[test]
    fn toggle_and_select_change() {
        let mut a = app(FORM);
        a.feed(key(TAB));
        a.feed(key(TAB));
        assert!(!a.is_on(3));
        assert_eq!(a.feed(key(SPACE)), [py("change", "wifi", "wifi")]);
        assert!(a.is_on(3));
        assert_eq!(a.get("wifi").as_deref(), Some("on"));
        a.feed(key(TAB));
        assert_eq!(a.get("unit").as_deref(), Some("C"));
        assert_eq!(a.feed(key(ENTER)), [py("change", "unit", "unit")]);
        assert_eq!(a.get("unit").as_deref(), Some("F"));
        a.feed(key(RIGHT));
        assert_eq!(a.get("unit").as_deref(), Some("C"));
        a.feed(key(LEFT));
        assert_eq!(a.get("unit").as_deref(), Some("F"));
    }

    #[test]
    fn builtin_actions() {
        // 1 a, 2 row, 3 quit, 4 clear, 5 log
        let src = "window\n  input \"A\" value=x\n  row\n    button \"Quit\"\n    button \"Clear\"\n    button \"Log\" on=append:/var/l.txt\n";
        let mut a = app(src);
        assert_eq!(a.get("a").as_deref(), Some("x"));
        typed(&mut a, "y");
        assert_eq!(a.get("a").as_deref(), Some("xy"));
        let press = center(&a, 4);
        assert!(a.feed(press).is_empty());
        assert_eq!(a.get("a").as_deref(), Some("x"));
        let press = center(&a, 5);
        assert_eq!(a.feed(press), [Action::Append("/var/l.txt".into())]);
        let press = center(&a, 3);
        assert_eq!(a.feed(press), [Action::Quit]);
    }

    #[test]
    fn escape_quits() {
        assert_eq!(app(FORM).feed(key(ESC)), [Action::Quit]);
    }

    #[test]
    fn click_on_nothing_is_inert() {
        let mut a = app(FORM);
        for (x, y) in [(1279, 719), (-5, -5), (0, 0), (i32::MAX, i32::MIN)] {
            assert!(a.feed(Input::Press { x, y }).is_empty());
            assert_eq!(a.focus(), Some(1));
        }
    }

    #[test]
    fn record_json_escapes_and_orders() {
        let mut a = app(
            "window\n  input \"Pulse\"\n  textarea #notes\n  toggle \"Wifi\" value=on\n  label #status\n",
        );
        typed(&mut a, "7\"2");
        a.set("notes", "a\nb").unwrap();
        assert_eq!(
            a.record_json(),
            r#"{"pulse":"7\"2","notes":"a\nb","wifi":"on"}"#
        );
    }

    #[test]
    fn get_set_roundtrip() {
        let src = "window\n  label #status\n  progress #p\n  gauge #g\n  select #u options=\"C,F\"\n  toggle #t\n  list #l\n  button #b \"Old\"\n  table #tb cols=\"A,B\"\n";
        let mut a = app(src);
        for (id, v) in [
            ("status", "Saved"),
            ("p", "40"),
            ("g", "-12"),
            ("u", "F"),
            ("t", "on"),
            ("l", "a\nb"),
            ("b", "New"),
            ("tb", "1,2\n3,4"),
        ] {
            a.set(id, v).unwrap_or_else(|e| panic!("set {id}={v}: {e}"));
            assert_eq!(a.get(id).as_deref(), Some(v), "{id}");
        }
        assert_eq!(a.rows_at(6), ["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn set_rejects_bad_values() {
        let src = "window\n  row #r\n    label #status\n  select #u options=\"C,F\"\n  progress #p\n  gauge #g\n  toggle #t\n  list #l\n  input #i max=4\n";
        let mut a = app(src);
        let long = "x".repeat(65);
        let rows = vec!["r"; 65].join("\n");
        for (id, v, want) in [
            ("nope", "x", "no-such-id"),
            ("r", "x", "read-only"),
            ("status", "a\u{7}", "bad-value"),
            ("status", "a\nb", "bad-value"),
            ("status", long.as_str(), "bad-value"),
            ("u", "K", "bad-value"),
            ("p", "101", "bad-value"),
            ("g", "abc", "bad-value"),
            ("t", "yes", "bad-value"),
            ("l", rows.as_str(), "bad-value"),
            ("i", "12345", "bad-value"),
        ] {
            assert_eq!(a.set(id, v), Err(want), "{id}={v:?}");
        }
        assert_eq!(a.get("status").as_deref(), Some(""));
    }

    #[test]
    fn dirty_tracking() {
        let mut a = app("window\n  input \"A\"\n  input \"B\"\n  label #status\n");
        assert_eq!(a.take_dirty(), [0]);
        assert!(a.take_dirty().is_empty());
        typed(&mut a, "x");
        assert_eq!(a.take_dirty(), [1]);
        a.feed(key(TAB));
        assert_eq!(a.take_dirty(), [1, 2]);
        a.set("status", "ok").unwrap();
        a.set("status", "ok2").unwrap();
        assert_eq!(a.take_dirty(), [3]);
    }

    /// 2026-11-28 form template: after Save the script puts the caret back
    /// in the first field (`app.focus`), so the next entry can be typed at
    /// once.  Only widgets Tab can reach take it.
    #[test]
    fn focus_id_moves_the_caret_from_python() {
        let mut a =
            app("window\n  input #a \"A\"\n  input #b \"B\"\n  button \"Save\"\n  label #status\n");
        a.take_dirty();
        a.feed(key(TAB));
        a.feed(key(TAB));
        assert_eq!(a.focus(), Some(3));
        a.take_dirty();
        a.focus_id("a").unwrap();
        assert_eq!(a.focus(), Some(1));
        assert_eq!(a.take_dirty(), [1, 3]);
        typed(&mut a, "x");
        assert_eq!(a.get("a").as_deref(), Some("x"));
        assert_eq!(a.focus_id("nope"), Err("no-such-id"));
        assert_eq!(a.focus_id("status"), Err("read-only"));
        assert_eq!(a.focus(), Some(1));
    }

    #[test]
    fn mark_dirty_queues_index() {
        // The medical engine glue marks a bound widget dirty when the bus
        // changed what it displays (2026-11-04, Task 7).
        let mut a = app("window\n  input \"A\"\n  input \"B\"\n  label #status\n  label #x\n");
        a.take_dirty();
        a.mark_dirty(3);
        assert_eq!(a.take_dirty(), [3]);
        a.mark_dirty(99); // out of range: ignored, never a panic
        assert!(a.take_dirty().is_empty());
    }

    #[test]
    fn stopwatch_timer_counts_up_only_while_running() {
        let mut a = app("window\n  timer #sw mode=up\n  timer #dn seconds=5\n");
        a.feed(Input::Tick { now_ms: 1000 });
        assert_eq!(a.get("sw").as_deref(), Some("0:00.0"));
        a.feed(Input::Tick { now_ms: 2000 }); // not started: stays at zero
        assert_eq!(a.get("sw").as_deref(), Some("0:00.0"));
        a.set("sw", "start").unwrap();
        a.take_dirty();
        a.feed(Input::Tick { now_ms: 3500 });
        assert_eq!(a.get("sw").as_deref(), Some("0:01.5"));
        assert!(!a.take_dirty().is_empty());
        a.set("sw", "stop").unwrap();
        a.feed(Input::Tick { now_ms: 9000 });
        assert_eq!(a.get("sw").as_deref(), Some("0:01.5"), "stopped");
        a.set("sw", "start").unwrap();
        a.feed(Input::Tick { now_ms: 70_000 });
        assert_eq!(a.get("sw").as_deref(), Some("1:02.5"), "resumes from 1.5 s");
        a.set("sw", "reset").unwrap();
        assert_eq!(a.get("sw").as_deref(), Some("0:00.0"));
        assert_eq!(a.set("sw", "bogus"), Err("bad-value"));
        // A countdown timer is still read-only from Python.
        assert_eq!(a.set("dn", "start"), Err("read-only"));
    }

    #[test]
    fn progress_with_seconds_fills_itself_and_stops_full() {
        let mut a = app("window\n  progress #p seconds=4\n  progress #q value=30\n");
        a.take_dirty();
        a.feed(Input::Tick { now_ms: 1000 }); // baseline
        assert_eq!(a.get("p").as_deref(), Some("0"));
        a.feed(Input::Tick { now_ms: 2000 }); // 1 s of 4
        assert_eq!(a.get("p").as_deref(), Some("25"));
        assert!(!a.take_dirty().is_empty());
        a.feed(Input::Tick { now_ms: 3000 });
        assert_eq!(a.get("p").as_deref(), Some("50"));
        a.feed(Input::Tick { now_ms: 9000 }); // long past the end
        assert_eq!(a.get("p").as_deref(), Some("100"));
        a.take_dirty();
        a.feed(Input::Tick { now_ms: 10_000 });
        assert!(a.take_dirty().is_empty(), "a full bar stays quiet");
        // A bar without `seconds` is untouched by ticks.
        assert_eq!(a.get("q").as_deref(), Some("30"));
    }

    #[test]
    fn clock_and_timer_ticks() {
        let mut a = app("window\n  clock\n  timer \"T\" seconds=2 on=rest\n");
        a.take_dirty();
        assert!(a.feed(Input::Tick { now_ms: 1000 }).is_empty());
        assert!(a.feed(Input::Tick { now_ms: 1500 }).is_empty());
        assert_eq!(a.value_at(2), "0:02");
        assert_eq!(
            a.feed(Input::Tick { now_ms: 3000 }),
            [py("done", "t", "rest")]
        );
        assert!(a.feed(Input::Tick { now_ms: 4000 }).is_empty());
        assert_eq!(a.value_at(2), "0:00");
        assert_eq!(a.get("t").as_deref(), Some("0"));
        a.feed(Input::Tick { now_ms: 3_723_000 });
        assert_eq!(a.value_at(1), "1:02:03");
        assert!(a.take_dirty().contains(&1));
    }

    #[test]
    fn canvas_emits_draw() {
        let mut a = app("window\n  canvas #plot h=50 on=paint\n");
        assert_eq!(
            a.feed(Input::Tick { now_ms: 0 }),
            [py("draw", "plot", "paint")]
        );
        assert!(a.feed(Input::Tick { now_ms: 10 }).is_empty());
        a.set("plot", "again").unwrap();
        assert_eq!(
            a.feed(Input::Tick { now_ms: 20 }),
            [py("draw", "plot", "paint")]
        );
    }

    #[test]
    fn slot_table_evicts_oldest() {
        let mut t: Slots<u8> = Slots::new();
        assert!(t.handles().is_empty());
        let h: Vec<u32> = (1..=5).map(|v| t.insert(v)).collect();
        assert_eq!(t.handles(), [h[4], h[1], h[2], h[3]]);
        assert!(t.get_mut(h[0]).is_none());
        assert_eq!(t.get_mut(h[1]).copied(), Some(2));
        assert_eq!(t.remove(h[2]), Some(3));
        let h6 = t.insert(6);
        assert!(t.get_mut(h[2]).is_none());
        assert_eq!(t.get_mut(h6).copied(), Some(6));
        assert!(t.get_mut(0xFFFF_FFFF).is_none());
        for h in t.handles() {
            assert!(t.remove(h).is_some());
        }
        assert!(t.is_empty());
    }

    #[test]
    fn never_panics_on_random_input() {
        let showcase = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/nxui/valid/showcase.nxui"),
        )
        .unwrap();
        let chars = ['a', '7', ' ', 'é', '"', '\\', '-', '.', '体'];
        for src in [FORM, showcase.as_str()] {
            let mut a = app(src);
            let mut s: u64 = 0x2545_F491_4F6C_DD1D;
            let mut now = 0u32;
            for _ in 0..10_000 {
                s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let r = (s >> 33) as u32;
                let input = match r % 4 {
                    0 => Input::Key {
                        code: (r >> 3) as u16 % 100,
                        ch: None,
                    },
                    1 => Input::Key {
                        code: 0,
                        ch: Some(chars[(r >> 3) as usize % chars.len()]),
                    },
                    2 => Input::Press {
                        x: (r >> 3) as i32 % 1500 - 100,
                        y: (r >> 13) as i32 % 900 - 100,
                    },
                    _ => {
                        now = now.wrapping_add(r % 5000);
                        Input::Tick { now_ms: now }
                    }
                };
                let _ = a.feed(input);
                let _ = a.take_dirty();
                let _ = a.record_json();
            }
        }
    }

    /// The USB sign-in window (2026-11-16, plan 3 Task 6): `usbsignin` fires
    /// from the Sign in button and from ENTER in the code field; `usbstop`
    /// from Stop; Close quits.  The engine then TAKES the password and code
    /// (`take_text`): the fields are empty before the action returns.
    #[test]
    fn usb_share_actions_and_take_text() {
        let mut a = app(USB_SHARE_DOC);
        let doc = a.doc();
        let user = doc.find("user").unwrap();
        let pw = doc.find("password").unwrap();
        let code = doc.find("code").unwrap();
        // Focus starts in the user field.
        assert!(typed(&mut a, "nurse1").is_empty());
        a.feed(key(TAB));
        assert!(typed(&mut a, "s3cret").is_empty());
        assert_eq!(a.display_value(pw), "******");
        a.feed(key(TAB));
        typed(&mut a, "123456");
        assert_eq!(a.feed(key(ENTER)), [Action::UsbSignIn]);
        assert_eq!(a.take_text("password").as_deref(), Some("s3cret"));
        assert_eq!(a.take_text("code").as_deref(), Some("123456"));
        assert_eq!(a.value_at(pw), "");
        assert_eq!(a.value_at(code), "");
        assert_eq!(a.value_at(user), "nurse1");
        // Only text fields can be taken; unknown ids are None.
        assert_eq!(a.take_text("status"), None);
        assert_eq!(a.take_text("nope"), None);
        // Buttons: Sign in, Close, Stop (focus order after the code field;
        // Stop moved to the end, apart from the primary action, 2026-11-27).
        a.feed(key(TAB));
        assert_eq!(a.feed(key(ENTER)), [Action::UsbSignIn]);
        a.feed(key(TAB));
        assert_eq!(a.feed(key(ENTER)), [Action::Quit]);
        a.feed(key(TAB));
        assert_eq!(a.feed(key(ENTER)), [Action::UsbStop]);
    }

    /// Kernel-set label text may run to 128 bytes (the passphrase line is
    /// 66); `set` - the Python path - keeps the 64-byte label cap.
    #[test]
    fn set_text_native_label_cap() {
        let mut a = app(USB_SHARE_DOC);
        let line = "Passphrase for the .zip files: abcde-fghjk-mnpqr-stvwx-yz012-34567";
        assert_eq!(a.set("passphrase", line), Err("bad-value"));
        assert_eq!(a.set_text_native("passphrase", line), Ok(()));
        assert_eq!(a.get("passphrase").as_deref(), Some(line));
        assert_eq!(
            a.set_text_native("passphrase", &"x".repeat(129)),
            Err("bad-value")
        );
        assert_eq!(a.set_text_native("passphrase", "a\nb"), Err("bad-value"));
        // Labels only: an input keeps its own rules.
        assert_eq!(a.set_text_native("user", "x"), Err("read-only"));
    }
}

// ── Phase 2 final review fixes ──────────────────────────────────────────────

mod review_fixes {
    use super::ui_layout::{layout, Metrics};
    use super::ui_markup::parse;
    use super::ui_runtime::{fit_text, idle_budget_ms, tail_start, App, Input};

    fn app(src: &str) -> App {
        let doc = parse(src).expect("parses");
        let lay = layout(
            &doc,
            1280,
            720,
            Metrics {
                char_w: 8,
                char_h: 16,
            },
        );
        App::new(doc, lay)
    }

    // Important #2: a password must never cross to a renderer in clear text.
    #[test]
    fn password_display_is_masked_but_get_is_real() {
        let mut a = app("window\n  input \"PIN\" kind=password\n");
        for c in "1234".chars() {
            a.feed(Input::Key {
                code: 0,
                ch: Some(c),
            });
        }
        assert_eq!(a.display_value(1), "****");
        assert_eq!(a.get("pin").as_deref(), Some("1234"));
    }

    // Important #4: on= that can never fire is rejected, not accepted silently.
    #[test]
    fn on_rejected_for_list_and_textarea() {
        for src in [
            "window\n  list #l on=pick\n",
            "window\n  textarea #t on=done\n",
        ] {
            assert_eq!(parse(src).unwrap_err().code, "unknown-attr", "{src}");
        }
    }

    // Important #5: rows and text are clipped to the widget's rect.
    #[test]
    fn tail_rows_fit_the_rect() {
        // 64 rows, rect 80 px, line 40 -> the last 2 rows (a log tail).
        assert_eq!(tail_start(64, 80, 40), 62);
        assert_eq!(tail_start(1, 80, 40), 0);
        assert_eq!(tail_start(5, 0, 40), 5);
        assert_eq!(tail_start(5, 100, 0), 5);
    }

    #[test]
    fn fit_text_respects_width_and_char_boundaries() {
        let w = |s: &str| i32::try_from(s.chars().count()).unwrap() * 16;
        assert_eq!(fit_text("abcdef", 48, w), "abc");
        assert_eq!(fit_text("abc", 480, w), "abc");
        assert_eq!(fit_text("äöü", 32, w), "äö");
        assert_eq!(fit_text("abc", 0, w), "");
        assert_eq!(fit_text("abc", -5, w), "");
    }

    // Important #1: the engine dozes when idle instead of spinning.
    #[test]
    fn idle_budget_dozes_only_when_nothing_is_pending() {
        assert_eq!(idle_budget_ms(true, 0), 0, "input this step: no doze");
        assert_eq!(idle_budget_ms(false, 0), 16, "idle: one frame");
        // Never sleep past the next timer/clock second edge.
        assert_eq!(idle_budget_ms(false, 999_995), 5);
        // Demo video stream (2026-11-21): a running stream cuts the doze to
        // its next frame deadline, so 60 fps is not quantised by the 16 ms idle.
        use super::ui_runtime::idle_budget_stream_ms;
        assert_eq!(idle_budget_stream_ms(false, 100, Some(4)), 4);
        assert_eq!(idle_budget_stream_ms(false, 100, None), 16);
        assert_eq!(idle_budget_stream_ms(true, 100, Some(4)), 0);
        assert_eq!(idle_budget_stream_ms(false, 100, Some(40)), 16);
    }
}

// ── LLM path: model-written NXUI scripts (nxui_script.rs) ───────────────────

mod llm_scripts {
    use super::nxui_script::{extract_document, is_nxui_script, nxui_script_problem};

    const GOOD: &str = r#"import ui
app = ui.load('''
window "Notes"
  input #note "Note"
  button "Save" on=append:/var/notes.txt
''')
app.run()
"#;

    #[test]
    fn nxui_script_detects_import() {
        assert!(is_nxui_script(GOOD.as_bytes()));
        assert!(is_nxui_script(
            b"import ui as u\nu.load('''window''').run()\n"
        ));
        assert!(!is_nxui_script(b"import uix\n"));
        assert!(!is_nxui_script(b"# import ui\nimport _gui\n"));
        assert!(!is_nxui_script(b"import _gui\n"));
    }

    /// 2026-11-04 host eval (qwen2.5-1.5b, visitor + barcode task): a valid
    /// window whose handler imports desktop libraries passed the gate and
    /// would only have shown an ImportError in the status label on the board.
    #[test]
    fn nxui_script_rejects_desktop_imports() {
        let visitor = r#"import ui
app = ui.load('''
window "Visitor"
  input #fname "First Name"
  button "Generate Barcode"
  label #status
''')
@app.on('generate_barcode')
def generate_barcode(ev):
    try:
        import barcode
        from barcode.writer import ImageWriter
        from PIL import Image
        app.set('status', 'ok')
    except Exception as e:
        app.set('status', str(e))
app.run()
"#;
        let p = nxui_script_problem(visitor.as_bytes()).expect("desktop import accepted");
        assert!(
            p.contains("barcode.writer") && p.contains("`barcode` widget"),
            "{p}"
        );
        for (line, needle) in [
            ("from PIL import Image", "`barcode` widget"),
            ("import qrcode", "`barcode` widget"),
            ("import tkinter as tk", "NXUI"),
            ("import matplotlib.pyplot as plt", "canvas"),
            ("import os, pygame", "NXUI"),
        ] {
            let body = GOOD.replacen("import ui\n", &format!("import ui\n{line}\n"), 1);
            let p = nxui_script_problem(body.as_bytes()).unwrap_or_default();
            assert!(p.contains(needle), "{line}: {p}");
        }
        // Device modules stay legal, the bare `barcode` shim included.
        for line in ["import _os", "import barcode", "import time, json"] {
            let body = GOOD.replacen("import ui\n", &format!("import ui\n{line}\n"), 1);
            assert_eq!(nxui_script_problem(body.as_bytes()), None, "{line}");
        }
    }

    #[test]
    fn nxui_script_accepts_valid_app() {
        assert_eq!(nxui_script_problem(GOOD.as_bytes()), None);
        let with_handler = r#"import ui
app = ui.load("""
window
  button "Go"
  label #status
""")
@app.on('go')
def go(e):
    app.set('status', 'hi')
app.run()
"#;
        assert_eq!(nxui_script_problem(with_handler.as_bytes()), None);
    }

    #[test]
    fn nxui_script_requires_inline_document() {
        for body in [
            "import ui\napp = ui.load_file('/var/a.nxui')\napp.run()\n",
            "import ui\nsrc = 'window'\napp = ui.load(src)\napp.run()\n",
            "import ui\napp.run()\n",
        ] {
            let msg = nxui_script_problem(body.as_bytes()).expect("rejected");
            assert!(msg.contains("ui.load('''"), "{body}: {msg}");
        }
    }

    #[test]
    fn nxui_script_extracts_both_quote_styles_and_dedents() {
        let a = "app = ui.load('''\n    window \"T\"\n      label \"x\"\n    ''')";
        assert_eq!(
            extract_document(a.as_bytes()).as_deref(),
            Some("window \"T\"\n  label \"x\"\n")
        );
        let b = "app = ui.load(\"\"\"window\n  label \"x\"\n\"\"\")";
        assert_eq!(
            extract_document(b.as_bytes()).as_deref(),
            Some("window\n  label \"x\"\n")
        );
    }

    #[test]
    fn nxui_script_reports_document_line_and_code() {
        let bad = "import ui\napp = ui.load('''\nwindow\n  input \"a\"\n  input \"b\" colour=red\n''')\napp.run()\n";
        let msg = nxui_script_problem(bad.as_bytes()).expect("rejected");
        assert!(msg.contains("line 3: unknown-attr"), "{msg}");
    }

    #[test]
    fn nxui_script_requires_run() {
        let msg =
            nxui_script_problem(b"import ui\napp = ui.load('''window''')\n").expect("rejected");
        assert!(msg.contains("app.run()"), "{msg}");
    }

    #[test]
    fn nxui_script_bans_widget_framework() {
        let mixed =
            "import ui\nimport gui\nw = gui.App()\napp = ui.load('''window''')\napp.run()\n";
        assert!(nxui_script_problem(mixed.as_bytes())
            .expect("rejected")
            .contains("gui.App"));
    }

    #[test]
    fn nxui_script_never_panics() {
        let s = GOOD.repeat(3) + "ui.load('''\"\"\" ''' é 体";
        for end in 0..=s.len() {
            if s.is_char_boundary(end) {
                let _ = nxui_script_problem(&s.as_bytes()[..end]);
                let _ = extract_document(&s.as_bytes()[..end]);
            }
        }
        // Raw bytes, not just char boundaries.
        for end in 0..=s.len() {
            let _ = nxui_script_problem(&s.as_bytes()[..end]);
        }
    }
}

// ── 0.5B design: static checks for the mistakes a small model makes ─────────
// (host eval 2026-11-03, qwen2.5-0.5b: scripts that passed the gate but used
// @app.run as a decorator, set widgets that do not exist, or wired buttons
// to handlers that were never defined.)

mod small_model_checks {
    use super::nxui_script::nxui_script_problem;

    fn problem(body: &str) -> String {
        nxui_script_problem(body.as_bytes()).expect("rejected")
    }

    #[test]
    fn run_used_as_decorator_is_rejected() {
        let body = "import ui\napp = ui.load('''\nwindow\n  label #status\n''')\n@app.run()\ndef run():\n    app.set('status', 'x')\n";
        assert!(
            problem(body).contains("not as a decorator"),
            "{}",
            problem(body)
        );
    }

    #[test]
    fn button_without_python_handler_is_named() {
        let body =
            "import ui\napp = ui.load('''\nwindow\n  button \"Count Rules\"\n''')\napp.run()\n";
        let msg = problem(body);
        assert!(msg.contains("count_rules"), "{msg}");
        assert!(msg.contains("@app.on('count_rules')"), "{msg}");
    }

    #[test]
    fn handler_no_widget_triggers_is_named() {
        let body = "import ui\napp = ui.load('''\nwindow\n  button \"Done\" on=quit\n''')\n@app.on('add')\ndef add(ev):\n    pass\napp.run()\n";
        let msg = problem(body);
        assert!(msg.contains("'add'") && msg.contains("never"), "{msg}");
    }

    #[test]
    fn set_or_get_of_unknown_id_is_named() {
        let body = "import ui\napp = ui.load('''\nwindow\n  input #note \"Note\"\n  button \"Add\"\n''')\n@app.on('add')\ndef add(ev):\n    app.set('todo', app.get('note'))\napp.run()\n";
        let msg = problem(body);
        assert!(msg.contains("'todo'") && msg.contains("note"), "{msg}");
    }

    #[test]
    fn bad_handler_message_lists_legal_forms() {
        let body = "import ui\napp = ui.load('''\nwindow\n  button \"Reset\" on=reset:/var/x\n''')\napp.run()\n";
        let msg = problem(body);
        assert!(
            msg.contains("bad-handler") && msg.contains("append:/var/x.txt"),
            "{msg}"
        );
    }

    #[test]
    fn builtin_only_and_well_wired_scripts_pass() {
        let builtin = "import ui\napp = ui.load('''\nwindow \"Log\"\n  input #note \"Note\"\n  row\n    button \"Save\" on=append:/var/log.txt\n    button \"Quit\"\n''')\napp.run()\n";
        assert_eq!(nxui_script_problem(builtin.as_bytes()), None);
        let wired = "import ui\napp = ui.load('''\nwindow\n  gauge #hr \"HR\" value=70\n  button \"Refresh\"\n  canvas #plot h=100 on=paint\n''')\n@app.on('refresh')\ndef refresh(ev):\n    app.set('hr', '72')\n@app.on('paint')\ndef paint(ev):\n    x, y, w, h = app.rect('plot')\napp.run()\n";
        assert_eq!(nxui_script_problem(wired.as_bytes()), None);
    }
}

// ── 0.5B design: deterministic normalization of mechanical omissions ───────

mod normalize_fixups {
    use super::nxui_script::{normalize, nxui_script_problem};

    fn norm(body: &str) -> String {
        String::from_utf8(normalize(body.as_bytes()).expect("changed")).unwrap()
    }

    #[test]
    fn adds_missing_os_and_firewall_imports_after_import_ui() {
        let body = "import ui\napp = ui.load('''\nwindow\n  button \"Go\"\n  label #status\n''')\n@app.on('go')\ndef go(ev):\n    rc, out = _os.run('status')\n    app.set('status', str(_firewall.rule_count()))\napp.run()\n";
        let out = norm(body);
        assert!(
            out.starts_with("import ui\nimport _os\nimport _firewall\n"),
            "{out}"
        );
        assert_eq!(nxui_script_problem(out.as_bytes()), None, "{out}");
    }

    #[test]
    fn save_paths_in_the_document_are_forced_under_var() {
        let body = "import ui\napp = ui.load(\'\'\'\nwindow\n  input #n \"Name\"\n  button \"A\" on=append:/rec/a.txt\n  button \"B\" on=save:notes.txt\n  button \"C\" on=save:./sub/c.txt\n  button \"D\" on=append:/var/d.txt\n  button \"E\" on=save:/var/../etc/e.txt\n  list #l rows=3 src=/rec/a.txt\n\'\'\')\nx = 'on=save:/rec/x.txt'\napp.run()\n";
        let out = norm(body);
        assert!(out.contains("on=append:/var/a.txt\n"), "{out}");
        assert!(out.contains("on=save:/var/notes.txt\n"), "{out}");
        assert!(out.contains("on=save:/var/c.txt\n"), "{out}");
        assert!(out.contains("on=append:/var/d.txt\n"), "{out}");
        assert!(out.contains("on=save:/var/e.txt\n"), "{out}");
        assert!(out.contains("src=/rec/a.txt\n"), "{out}");
        assert!(out.contains("x = 'on=save:/rec/x.txt'\n"), "{out}");
        assert_eq!(nxui_script_problem(out.as_bytes()), None, "{out}");
    }

    #[test]
    fn drops_empty_value_attributes_inside_the_document_only() {
        let body = "import ui\napp = ui.load('''\nwindow\n  input #item \"Item\" value=\n  input #b \"B\" value=\"\" max=4\n''')\nx = 'value='\napp.run()\n";
        let out = norm(body);
        assert!(out.contains("  input #item \"Item\"\n"), "{out}");
        assert!(out.contains("  input #b \"B\" max=4\n"), "{out}");
        assert!(
            out.contains("x = 'value='"),
            "code outside the document is untouched: {out}"
        );
        assert_eq!(nxui_script_problem(out.as_bytes()), None, "{out}");
    }

    #[test]
    fn decorator_run_becomes_a_final_call() {
        let body = "import ui\napp = ui.load('''\nwindow\n  label #status\n''')\n@app.run()\ndef start():\n    app.set('status', 'x')\n";
        let out = norm(body);
        assert!(!out.contains("@app.run"), "{out}");
        assert!(out.trim_end().ends_with("app.run()"), "{out}");
    }

    #[test]
    fn missing_run_is_appended_with_the_window_variable() {
        let out = norm("import ui\nwin = ui.load('''window''')\n");
        assert!(out.trim_end().ends_with("win.run()"), "{out}");
    }

    #[test]
    fn clean_scripts_and_non_nxui_scripts_are_left_alone() {
        let clean = "import ui\nimport _os\napp = ui.load('''\nwindow\n  button \"Quit\"\n''')\napp.run()\n";
        assert!(normalize(clean.as_bytes()).is_none());
        assert!(normalize(b"import _gui\n_os.run('x')\n").is_none());
    }

    #[test]
    fn builtin_handler_name_gets_a_specific_message() {
        let body = "import ui\napp = ui.load('''\nwindow\n  button \"Quit\"\n''')\n@app.on('quit')\ndef quit(ev):\n    pass\napp.run()\n";
        let msg = nxui_script_problem(body.as_bytes()).expect("rejected");
        assert!(msg.contains("built in") && msg.contains("on=quit"), "{msg}");
    }

    // 2026-11-28 host eval: larger models write a Python handler for a button
    // whose built-in on= already does the job, then repeat it after feedback.
    #[test]
    fn handler_shadowed_by_a_builtin_action_is_deleted() {
        let body = "import ui\napp = ui.load('''\nwindow\n  input #note \"Note\"\n  button #save \"Save\" on=append:/var/n.txt\n  button #go \"Go\"\n''')\n\n@app.on('save')\ndef save(ev):\n    x = 1\n\n    y = 2\n\n@app.on(\"go\")\ndef go(ev):\n    app.set('note', 'hi')\n\napp.run()\n";
        assert!(nxui_script_problem(body.as_bytes())
            .expect("rejected before")
            .contains("handler 'save' is never called"));
        let out = norm(body);
        assert!(!out.contains("def save"), "{out}");
        assert!(!out.contains("y = 2"), "the whole body goes: {out}");
        assert!(
            out.contains("@app.on(\"go\")\ndef go(ev):\n    app.set('note', 'hi')\n"),
            "{out}"
        );
        assert!(
            out.contains("on=append:/var/n.txt"),
            "the document is untouched: {out}"
        );
        assert_eq!(nxui_script_problem(out.as_bytes()), None, "{out}");
    }

    #[test]
    fn a_handler_no_widget_names_is_left_for_the_gate() {
        // Not dead code the document explains: the model meant behaviour the
        // window does not have, so the operator must not get it silently.
        let body = "import ui\napp = ui.load('''\nwindow\n  label #status\n''')\n@app.on('refresh')\ndef refresh(ev):\n    app.set('status', 'x')\n@app.on('error')\ndef error(ev):\n    pass\napp.run()\n";
        assert!(normalize(body.as_bytes()).is_none());
        assert!(nxui_script_problem(body.as_bytes())
            .expect("still rejected")
            .contains("handler 'refresh' is never called"));
    }

    #[test]
    fn normalize_never_panics() {
        let s = "import ui\napp = ui.load('''\n  x value= _os. _firewall. @app.run( é\n''')\n@app.on('x')\ndef x():\n"
            .repeat(2);
        for end in 0..=s.len() {
            let _ = normalize(&s.as_bytes()[..end]);
        }
    }
}

// ── Review fix: Check 2's parenthesis scan and triple-quoted strings ───────

mod paren_scan {
    use super::nxui_script::python_parens_balanced;

    #[test]
    fn apostrophe_inside_triple_quoted_document_is_not_a_quote() {
        let body =
            "import ui\napp = ui.load('''\nwindow\n  label \"Today's vitals\"\n''')\napp.run()\n";
        assert!(python_parens_balanced(body.as_bytes()));
        let dq = "x = f(\"\"\"it's (fine\"\"\")\n";
        assert!(python_parens_balanced(dq.as_bytes()));
    }

    #[test]
    fn real_imbalance_is_still_caught() {
        assert!(!python_parens_balanced(b"print((1)\n"));
        assert!(!python_parens_balanced(b"x = f(')')\ny = (\n"));
        assert!(python_parens_balanced(b"x = f(')')\n"));
        assert!(python_parens_balanced(b"s = 'a\\'b'\nf(s)\n"));
    }
}

mod small_model_messages {
    use super::nxui_script::nxui_script_problem;

    /// The 0.5B gives one button a builtin action AND a Python handler
    /// (host eval 2026-11-03, todo task, 3/3 attempts): name the widget, its
    /// builtin, and both ways out.
    #[test]
    fn handler_shadowed_by_a_builtin_on_names_the_widget() {
        let body = "import ui\napp = ui.load('''\nwindow\n  input #item \"Item\"\n  button \"Add\" on=append:/var/todos.txt\n''')\n@app.on('add')\ndef add(ev):\n    pass\napp.run()\n";
        let msg = nxui_script_problem(body.as_bytes()).expect("rejected");
        assert!(
            msg.contains("'Add'") && msg.contains("on=append:/var/todos.txt"),
            "{msg}"
        );
        assert!(msg.contains("remove"), "{msg}");
    }
}

// ── barcode widget (2026-11-03) ─────────────────────────────────────────────

#[test]
fn barcode_widget_schema() {
    ok(&["barcode #tag value=\"ABC-123\""]);
    ok(&["barcode #tag \"Sample\" format=code128 value=\"LOT 42\" h=120"]);
    ok(&["barcode #tag format=datamatrix value=\"x\""]);
    ok(&["barcode \"Patient wristband\""]); // id from the caption slug
    bad(&["barcode #tag format=pdf417"], "bad-value");
    bad(&["barcode #tag h=20"], "bad-value");
    bad(&["barcode #tag on=quit"], "unknown-attr");
    // Value up to 256 bytes (a URL or UDI string), not the 64-byte text cap.
    let long = format!("barcode #tag value=\"{}\"", "a".repeat(256));
    ok(&[long.as_str()]);
    let too_long = format!("barcode #tag value=\"{}\"", "a".repeat(257));
    bad(&[too_long.as_str()], "text-too-long");
}

#[test]
fn barcode_height_is_caption_plus_h() {
    let l = lay(
        "window\n  barcode #a value=\"x\"\n  barcode #b \"Cap\" value=\"x\" h=100\n",
        1280,
        720,
    );
    // default h=160; caption adds one line (24 at size m).
    assert_eq!(l.rects[1].h, 160);
    assert_eq!(l.rects[2].h, 24 + 100);
}

#[test]
fn barcode_value_is_settable_text() {
    let doc = parse("window\n  barcode #tag value=\"A1\"\n").unwrap();
    let lay = layout(&doc, 640, 480, M8);
    let mut a = ui_runtime::App::new(doc, lay);
    assert_eq!(a.get("tag").as_deref(), Some("A1"));
    a.take_dirty();
    a.set("tag", "https://example.org/p?id=7").unwrap();
    assert_eq!(a.get("tag").as_deref(), Some("https://example.org/p?id=7"));
    assert!(a.take_dirty().contains(&1));
    assert_eq!(a.set("tag", &"z".repeat(257)), Err("bad-value"));
    assert_eq!(a.set("tag", "tab\there"), Err("bad-value"));
}

#[test]
fn barcode_takes_the_full_column_width() {
    let doc = parse("window \"Label\"\n  barcode #tag \"Sample\" format=datamatrix value=\"SN-0042\" h=300\n  button \"Next\"\n").unwrap();
    // The device metrics (8x16 font), not the M8 test metrics.
    let l = layout(
        &doc,
        1280,
        800,
        ui_layout::Metrics {
            char_w: 8,
            char_h: 16,
        },
    );
    eprintln!("rects {:?}", l.rects);
    assert!(l.rects[1].w > 0, "barcode got no width: {:?}", l.rects[1]);
    assert_eq!(l.rects[1].w, l.rects[0].w - 32);
}

// ── Medical widgets (2026-11-04): wave, vital, vital_group, alarm_bar ───────

fn medical_wrap(body: &str) -> String {
    format!("// medical\nwindow \"m\"\n{body}")
}

#[test]
fn medical_kinds_parse() {
    let doc = parse(&medical_wrap(
        "  wave src=ecg_ii speed=25 color=ecg\n  vital src=spo2 lo=90\n  vital_group src=nibp layout=bp\n  alarm_bar\n",
    ))
    .expect("medical kinds parse");
    let kinds: Vec<Kind> = doc.nodes.iter().map(|n| n.kind).collect();
    assert_eq!(
        kinds,
        [
            Kind::Window,
            Kind::Wave,
            Kind::Vital,
            Kind::VitalGroup,
            Kind::AlarmBar
        ]
    );
    assert_eq!(doc.nodes[1].id, "ecg_ii");
    assert_eq!(doc.nodes[2].id, "spo2");
    assert_eq!(doc.nodes[3].id, "nibp");
    // alarm_bar is not an id kind: nothing addresses it.
    assert_eq!(doc.nodes[4].id, "");
}

#[test]
fn medical_kind_names_round_trip() {
    for n in ["wave", "vital", "vital_group", "alarm_bar"] {
        assert_eq!(Kind::from_name(n).expect(n).name(), n);
    }
}

#[test]
fn wave_requires_src() {
    assert_eq!(
        code(&medical_wrap("  wave speed=25\n")),
        (3, "missing-attr")
    );
}

#[test]
fn wave_bad_speed() {
    assert_eq!(
        code(&medical_wrap("  wave src=ecg_ii speed=30\n")),
        (3, "bad-value")
    );
}

#[test]
fn wave_enums_accept_every_listed_value() {
    for s in ["50", "25", "12.5", "6.25"] {
        parse(&medical_wrap(&format!("  wave src=a speed={s}\n"))).expect(s);
    }
    for s in ["auto", "5", "10", "20"] {
        parse(&medical_wrap(&format!("  wave src=a scale={s}\n"))).expect(s);
    }
    for c in [
        "ecg", "spo2", "art", "pap", "cvp", "co2", "resp", "temp", "eeg", "gray",
    ] {
        parse(&medical_wrap(&format!("  wave src=a color={c}\n"))).expect(c);
    }
    assert_eq!(
        code(&medical_wrap("  wave src=a scale=15\n")),
        (3, "bad-value")
    );
    assert_eq!(
        code(&medical_wrap("  wave src=a color=red\n")),
        (3, "bad-value")
    );
}

#[test]
fn wave_h_range() {
    parse(&medical_wrap("  wave src=a h=32\n  wave src=b h=600\n")).expect("bounds");
    assert_eq!(code(&medical_wrap("  wave src=a h=31\n")), (3, "bad-value"));
    assert_eq!(
        code(&medical_wrap("  wave src=a h=601\n")),
        (3, "bad-value")
    );
}

#[test]
fn vital_lo_ge_hi() {
    assert_eq!(
        code(&medical_wrap("  vital src=hr lo=120 hi=50\n")),
        (3, "bad-value")
    );
    assert_eq!(
        code(&medical_wrap("  vital src=hr lo=50 hi=50\n")),
        (3, "bad-value")
    );
    // One bound alone is fine; negative bounds are fine.
    parse(&medical_wrap(
        "  vital src=hr hi=50\n  vital src=t lo=-5 hi=5\n",
    ))
    .expect("ok");
}

#[test]
fn vital_digits_range_and_missing_src() {
    // E3 (final review 2026-11-04): values are x10 fixed point, one decimal.
    parse(&medical_wrap("  vital src=a digits=1\n")).expect("1 ok");
    assert_eq!(
        code(&medical_wrap("  vital src=a digits=2\n")),
        (3, "bad-value")
    );
    assert_eq!(
        code(&medical_wrap("  vital lo=1 hi=2\n")),
        (3, "missing-attr")
    );
}

#[test]
fn vital_group_layout_enum() {
    for l in ["bp", "pair", "triple"] {
        parse(&medical_wrap(&format!(
            "  vital_group src=nibp layout={l}\n"
        )))
        .expect(l);
    }
    assert_eq!(
        code(&medical_wrap("  vital_group src=nibp layout=quad\n")),
        (3, "bad-value")
    );
}

#[test]
fn signal_bad_token() {
    for bad in [
        "ECG",
        "1ecg",
        "ecg-ii",
        "bed2.",
        ".hr",
        "a.b.c",
        "bed2..hr",
        "\"x\u{e9}\"",
    ] {
        assert_eq!(
            code(&medical_wrap(&format!("  wave src={bad}\n"))),
            (3, "bad-value"),
            "{bad}"
        );
    }
    // 24-char parts pass, 25 do not.
    let ok = "a".repeat(24);
    parse(&medical_wrap(&format!("  wave src={ok}.{ok}\n"))).expect("24+24");
    let long = "a".repeat(25);
    assert_eq!(
        code(&medical_wrap(&format!("  wave src={long}\n"))),
        (3, "bad-value")
    );
}

#[test]
fn bed_prefixed_src_slugs_id() {
    let doc = parse(&medical_wrap("  wave src=bed2.hr\n")).expect("parses");
    assert_eq!(doc.nodes[1].id, "bed2_hr");
}

#[test]
fn medical_id_precedence_id_then_text_then_src() {
    let doc = parse(&medical_wrap(
        "  wave #mine \"Lead II\" src=ecg_ii\n  wave \"Lead II\" src=ecg_i\n  wave src=ecg_iii\n",
    ))
    .expect("parses");
    assert_eq!(doc.nodes[1].id, "mine");
    assert_eq!(doc.nodes[2].id, "lead_ii");
    assert_eq!(doc.nodes[3].id, "ecg_iii");
}

#[test]
fn medical_duplicate_src_is_duplicate_id() {
    assert_eq!(
        code(&medical_wrap("  wave src=a\n  vital src=a\n")),
        (4, "duplicate-id")
    );
}

#[test]
fn alarm_bar_takes_no_attrs_and_no_children() {
    assert_eq!(
        code(&medical_wrap("  alarm_bar src=a\n")),
        (3, "unknown-attr")
    );
    assert_eq!(
        code(&medical_wrap("  alarm_bar\n    label \"x\"\n")),
        (4, "leaf-has-children")
    );
    // Common attrs still apply to every kind, as for existing widgets.
    parse(&medical_wrap("  alarm_bar size=l\n")).expect("common attrs");
}

#[test]
fn layout_wave_uses_h() {
    let l = lay(&medical_wrap("  wave src=ecg_ii h=150\n"), 1280, 720);
    assert_eq!(l.rects[1].h, 150);
    let l = lay(&medical_wrap("  wave src=ecg_ii\n"), 1280, 720);
    assert_eq!(l.rects[1].h, 96);
}

#[test]
fn layout_medical_heights() {
    let l = lay(
        &medical_wrap("  vital src=a\n  vital src=b size=l\n  vital_group src=c\n  alarm_bar\n"),
        1280,
        2000,
    );
    assert_eq!(l.rects[1].h, 120);
    assert_eq!(l.rects[2].h, 180);
    assert_eq!(l.rects[3].h, 120);
    assert_eq!(l.rects[4].h, 40);
}

#[test]
fn monitoring_doc_reserves_footer_band() {
    // Ruling 1 (2026-11-04): a document with any medical widget keeps the
    // bottom FOOTER_H px free for the engine's fixed footer, so content that
    // reaches into the band is overflow; other documents may use it.
    use ui_layout::{footer_rect, has_monitoring, FOOTER_H};
    assert_eq!(FOOTER_H, 28);
    assert!(has_monitoring(
        &parse(&medical_wrap("  alarm_bar\n")).unwrap()
    ));
    assert!(!has_monitoring(&parse("window\n  label \"x\"\n").unwrap()));
    assert_eq!(footer_rect(1280, 720), rect(0, 692, 1280, 28));
    // Same geometry (a 40 px widget, then a canvas ending at y = 710), once
    // as a monitoring document and once as a plain one.
    let top = lay(&medical_wrap("  alarm_bar\n"), 1280, 720).rects[1].y;
    let h = 710 - top - 40 - 8;
    let med = lay(
        &medical_wrap(&format!("  alarm_bar\n  canvas #c h={h}\n")),
        1280,
        720,
    );
    let plain = lay(
        &medical_wrap(&format!("  canvas #a h=40\n  canvas #c h={h}\n")),
        1280,
        720,
    );
    assert_eq!(med.rects[2], plain.rects[2]);
    assert_eq!(med.rects[2].y + med.rects[2].h, 710);
    assert!(!plain.overflow, "a plain document may use the band");
    assert!(
        med.overflow,
        "a monitoring document must not reach into the band"
    );
}

/// I6 (medical final review 2026-11-04): `monitor` embeds the checked
/// document as a Python literal; every byte must survive verbatim.  The
/// expected strings are what CPython's `repr`-compatible escaping parses
/// back to the input.
#[test]
fn py_str_literal_escapes_quote_backslash_and_controls() {
    use nxui_script::py_str_literal;
    assert_eq!(py_str_literal("window \"m\""), "'window \"m\"'");
    assert_eq!(py_str_literal("a'b\\c"), "'a\\'b\\\\c'");
    assert_eq!(py_str_literal("x\n  y\r\t"), "'x\\n  y\\r\\t'");
    assert_eq!(py_str_literal("\u{1}\u{7f}"), "'\\x01\\x7f'");
    assert_eq!(py_str_literal("µV °C"), "'µV °C'");
    assert_eq!(py_str_literal("'''"), "'\\'\\'\\''");
}

// ── Phase 2a widgets (2026-11-04): trend ... bed_grid ───────────────────────

#[test]
fn phase2a_kinds_parse() {
    let doc = parse(&medical_wrap(
        "  trend src=hr window=4h\n  trend_table src=\"hr,spo2\"\n  events options=\"A,B\"\n  case_timer\n  nibp_cycle\n  infusion src=propofol\n  fluid_balance src=\"uo,ebl\"\n  bed_grid beds=4\n",
    ))
    .expect("phase 2a kinds parse");
    let kinds: Vec<Kind> = doc.nodes.iter().skip(1).map(|n| n.kind).collect();
    assert_eq!(
        kinds,
        [
            Kind::Trend,
            Kind::TrendTable,
            Kind::Events,
            Kind::CaseTimer,
            Kind::NibpCycle,
            Kind::Infusion,
            Kind::FluidBalance,
            Kind::BedGrid
        ]
    );
    let ids: Vec<&str> = doc.nodes.iter().skip(1).map(|n| n.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "hr_trend",
            "hr_spo2_table",
            "events",
            "case",
            "nibp_cycle",
            "propofol",
            "fluid_balance",
            "bed_grid"
        ]
    );
    for n in [
        "trend",
        "trend_table",
        "events",
        "case_timer",
        "nibp_cycle",
        "infusion",
        "fluid_balance",
        "bed_grid",
    ] {
        assert_eq!(Kind::from_name(n).map(Kind::name), Some(n));
    }
}

#[test]
fn phase2a_text_beats_fallback_id() {
    let doc = parse(&medical_wrap(
        "  events \"Case marks\" options=\"A\"\n  case_timer \"Tourniquet\" kind=tourniquet\n  bed_grid #wards beds=2\n",
    ))
    .unwrap();
    assert_eq!(doc.nodes[1].id, "case_marks");
    assert_eq!(doc.nodes[2].id, "tourniquet");
    assert_eq!(doc.nodes[3].id, "wards");
}

#[test]
fn signal_list_rule() {
    parse(&medical_wrap("  trend_table src=\"hr,spo2\"\n")).expect("two");
    parse(&medical_wrap("  trend_table src=\"a,b,c,d,e,f\"\n")).expect("six");
    parse(&medical_wrap("  trend_table src=\"bed2.hr\"\n")).expect("one, bed prefix");
    for bad in [
        "a,b,c,d,e,f,g",
        "hr,,spo2",
        "hr,",
        ",hr",
        "hr,SpO2",
        "hr,1x",
    ] {
        assert_eq!(
            code(&medical_wrap(&format!("  trend_table src=\"{bad}\"\n"))),
            (3, "bad-value"),
            "{bad}"
        );
    }
    assert_eq!(
        code(&medical_wrap("  fluid_balance src=\"uo, ebl\"\n")),
        (3, "bad-value")
    );
}

#[test]
fn trend_lo_ge_hi() {
    assert_eq!(
        code(&medical_wrap("  trend src=hr lo=120 hi=50\n")),
        (3, "bad-value")
    );
    assert_eq!(
        code(&medical_wrap("  trend src=hr lo=50 hi=50\n")),
        (3, "bad-value")
    );
    parse(&medical_wrap("  trend src=hr lo=50 hi=120\n")).expect("ok");
}

#[test]
fn phase2a_ranges_and_enums() {
    for (line, ok) in [
        ("trend src=a h=48", true),
        ("trend src=a h=47", false),
        ("trend src=a h=601", false),
        ("trend src=a window=24h", true),
        ("trend src=a window=2h", false),
        ("trend_table src=a rows=20", true),
        ("trend_table src=a rows=21", false),
        ("trend_table src=a interval=1m", true),
        ("trend_table src=a interval=10m", false),
        ("case_timer seconds=60", true),
        ("case_timer seconds=59", false),
        ("case_timer kind=redose", true),
        ("case_timer kind=other", false),
        ("case_timer bed=8", true),
        ("case_timer bed=9", false),
        ("nibp_cycle src=nibp bed=0", true),
        ("nibp_cycle bed=9", false),
        ("bed_grid beds=8 cols=4 mode=case", true),
        ("bed_grid beds=9", false),
        ("bed_grid beds=0", false),
        ("bed_grid beds=2 cols=5", false),
        ("bed_grid beds=2 mode=x", false),
        ("events options=\"a,b,c,d,e,f,g,h\"", true),
        ("events options=\"a,b,c,d,e,f,g,h,i\"", false),
    ] {
        assert_eq!(
            parse(&medical_wrap(&format!("  {line}\n"))).is_ok(),
            ok,
            "{line}"
        );
    }
}

#[test]
fn phase2a_required_attrs() {
    for (line, attr) in [
        ("trend h=100", "src"),
        ("trend_table rows=3", "src"),
        ("events on=x", "options"),
        ("infusion label=x", "src"),
        ("fluid_balance label=x", "src"),
    ] {
        assert_eq!(
            code(&medical_wrap(&format!("  {line}\n"))),
            (3, "missing-attr"),
            "{attr}"
        );
    }
}

#[test]
fn bed_grid_requires_beds() {
    assert_eq!(
        code(&medical_wrap("  bed_grid cols=2\n")),
        (3, "missing-attr")
    );
}

#[test]
fn layout_heights_phase2a() {
    let l = lay(
        &medical_wrap(
            "  trend src=a\n  trend src=b h=200\n  trend_table src=c\n  trend_table src=d rows=3\n  events options=a\n  case_timer\n  nibp_cycle\n  infusion src=p\n  fluid_balance src=uo\n  bed_grid #g1 beds=4\n  bed_grid #g2 beds=5 cols=2\n  bed_grid #g3 beds=1\n",
        ),
        1280,
        4000,
    );
    let hs: Vec<i32> = l.rects[1..].iter().map(|r| r.h).collect();
    assert_eq!(hs, [120, 200, 360, 160, 56, 80, 80, 56, 120, 140, 420, 140]);
}

#[test]
fn phase2a_widgets_reserve_footer() {
    use ui_layout::has_monitoring;
    for w in [
        "trend src=a",
        "trend_table src=a",
        "events options=a",
        "case_timer",
        "nibp_cycle",
        "infusion src=a",
        "fluid_balance src=a",
        "bed_grid beds=1",
    ] {
        assert!(
            has_monitoring(&parse(&medical_wrap(&format!("  {w}\n"))).unwrap()),
            "{w}"
        );
    }
}

#[test]
fn vital_and_trend_same_src_no_collision() {
    let doc = parse(&medical_wrap(
        "  vital src=hr\n  trend src=hr\n  trend src=bed2.hr\n  trend_table src=\"hr,spo2\"\n  trend #mine src=spo2\n  trend \"Heart\" src=nibp\n",
    ))
    .expect("no collision");
    let ids: Vec<&str> = doc.nodes.iter().skip(1).map(|n| n.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "hr",
            "hr_trend",
            "bed2_hr_trend",
            "hr_spo2_table",
            "mine",
            "heart"
        ]
    );
    // 24-char cap: the signal part is truncated, the suffix kept.
    let long = "a".repeat(24);
    let doc = parse(&medical_wrap(&format!(
        "  trend src={long}\n  trend_table src={long}\n"
    )))
    .unwrap();
    assert_eq!(doc.nodes[1].id, format!("{}_trend", "a".repeat(18)));
    assert_eq!(doc.nodes[2].id, format!("{}_table", "a".repeat(18)));
    assert!(doc.nodes[1].id.len() <= 24);
}

// ── Phase 2b Task 1: canonical renderer (ui_markup::render) ───────────────

fn same_tree(a: &ui_markup::Doc, b: &ui_markup::Doc) -> bool {
    a.nodes.len() == b.nodes.len()
        && a.nodes.iter().zip(&b.nodes).all(|(x, y)| {
            x.kind == y.kind
                && x.id == y.id
                && x.text == y.text
                && x.attrs == y.attrs
                && x.depth == y.depth
                && x.children == y.children
        })
}

fn assert_round_trip(src: &str, origin: &str) {
    let doc = parse(src).unwrap_or_else(|e| panic!("{origin}: {}", e.message()));
    let rendered = ui_markup::render(&doc);
    let again = parse(&rendered)
        .unwrap_or_else(|e| panic!("{origin}: render unparsable: {}\n{rendered}", e.message()));
    assert!(
        same_tree(&doc, &again),
        "{origin}: round trip changed the tree\n{rendered}"
    );
}

#[test]
fn render_round_trips_every_valid_fixture() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/nxui/valid");
    let mut files: Vec<_> = std::fs::read_dir(&root)
        .expect("fixture dir")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "nxui"))
        .collect();
    files.sort();
    assert!(!files.is_empty());
    for path in files {
        let src = std::fs::read_to_string(&path).expect("utf-8 fixture");
        assert_round_trip(&src, &path.display().to_string());
    }
}

#[test]
fn render_round_trips_shipped_presets() {
    let dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".agents/nexusai/medical/presets");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .expect("preset dir")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "nxui"))
        .collect();
    files.sort();
    assert!(!files.is_empty());
    for path in files {
        let src = std::fs::read_to_string(&path).expect("utf-8 preset");
        assert_round_trip(&src, &path.display().to_string());
    }
}

#[test]
fn render_quotes_and_escapes() {
    // A WORD value stays bare, anything else is quoted; `"` and `\` escape;
    // a slugged id is not written as `#id`.
    let src =
        "window \"T\"\n  label \"a \\\"b\\\\ c\"\n  button #go \"Go\" on=\"save:/var/a b.txt\"\n";
    let doc = parse(src).unwrap();
    let out = ui_markup::render(&doc);
    assert!(out.contains("label \"a \\\"b\\\\ c\""), "{out}");
    assert!(
        out.contains("button #go \"Save\"") || out.contains("button #go"),
        "{out}"
    );
    assert!(out.contains("on=\"save:/var/a b.txt\""), "{out}");
    // `label`'s id is slug-derived (`a_b_c`), never written back.
    assert!(!out.contains("#a_b_c"), "{out}");
    assert_round_trip(src, "quotes");
}

// Pointer idle-hide (2026-11-07): shown only while the mouse moves.
mod pointer_idle_tests {
    use super::pointer_idle::{step, Step, HIDE_AFTER_MS};

    #[test]
    fn a_new_window_opens_without_the_pointer() {
        assert_eq!(step(true, false, false, 0), Step::Baseline);
        // Even if the position differs from a stale sample: first wins.
        assert_eq!(step(true, true, false, 0), Step::Baseline);
    }

    #[test]
    fn movement_shows_it_and_restarts_the_timer() {
        assert_eq!(step(false, true, false, 99_999), Step::Show);
        assert_eq!(step(false, true, true, 99_999), Step::Show);
    }

    #[test]
    fn idle_hides_it_once_after_the_timeout() {
        assert_eq!(step(false, false, true, HIDE_AFTER_MS - 1), Step::Keep);
        assert_eq!(step(false, false, true, HIDE_AFTER_MS), Step::Hide);
        // Already hidden: nothing more to do however long it idles.
        assert_eq!(step(false, false, false, HIDE_AFTER_MS * 10), Step::Keep);
    }
}

// ── Persistence status chrome (degraded final review I-1, 2026-11-27) ─────

mod status_chrome {
    use super::persistence_policy::{alarm_limits_label, indicator, indicator_short, PersistState};
    use super::ui_layout::{
        layout_filled, layout_with_status, text_px, Chrome, Metrics, Rect, Status, FOOTER_DEMO,
        FOOTER_SIM, FOOTER_TEXT, PAD,
    };
    use super::ui_markup::parse;

    /// The device glyph cell (`font::CHAR_W` x `CHAR_H`).
    const DEV: Metrics = Metrics {
        char_w: 8,
        char_h: 16,
    };
    /// Every tier `make test-gui-resolutions` mode-sets (its RENDER_MODES and
    /// MODE_SET_ONLY): the scale ladder 640x480 .. 3840x2160.
    const TIERS: [(i32, i32); 7] = [
        (640, 480),
        (1280, 720),
        (1366, 768),
        (1920, 1080),
        (1920, 1200),
        (2560, 1440),
        (3840, 2160),
    ];

    fn status(state: PersistState, monitoring: bool) -> Status {
        Status {
            full: indicator(state).unwrap(),
            short: indicator_short(state).unwrap(),
            alarm: if monitoring {
                alarm_limits_label(state, false)
            } else {
                None
            },
        }
    }

    fn hit(a: Rect, b: Rect) -> bool {
        a.w > 0
            && a.h > 0
            && b.w > 0
            && b.h > 0
            && a.x < b.x + b.w
            && b.x < a.x + a.w
            && a.y < b.y + b.h
            && b.y < a.y + a.h
    }

    fn inside(r: Rect, sw: i32, sh: i32) -> bool {
        r.x >= 0 && r.y >= 0 && r.x + r.w <= sw && r.y + r.h <= sh
    }

    /// Every chrome rectangle is on screen, none overlaps another, the title
    /// text or any content widget, and every label is there.
    fn assert_clean(case: &str, src: &str, sw: i32, sh: i32, worst: &str, st: Status) -> Chrome {
        let doc = parse(src).unwrap_or_else(|e| panic!("{case}: {}", e.message()));
        let (lay, c) = layout_with_status(&doc, sw, sh, DEV, true, worst, Some(st));
        let mut chrome_rects: Vec<(String, Rect)> = c
            .labels
            .iter()
            .map(|(t, r)| (String::from(*t), *r))
            .collect();
        if let Some(t) = c.footer_text {
            assert_eq!(
                t.w,
                text_px(worst, 1, DEV),
                "{case} {sw}x{sh}: footer text cut"
            );
            chrome_rects.push((String::from("footer text"), t));
        }
        if !doc.nodes[0].text.is_empty() {
            chrome_rects.push((
                String::from("title"),
                Rect {
                    x: 16,
                    y: 8,
                    w: text_px(&doc.nodes[0].text, 3, DEV),
                    h: DEV.char_h * 3,
                },
            ));
        }
        for (i, (na, a)) in chrome_rects.iter().enumerate() {
            // A title wider than the screen is clipped by the screen, as before.
            if na != "title" {
                assert!(
                    inside(*a, sw, sh),
                    "{case} {sw}x{sh}: {na} off screen {a:?}"
                );
            }
            for (nb, b) in &chrome_rects[i + 1..] {
                assert!(
                    !hit(*a, *b),
                    "{case} {sw}x{sh}: {na} {a:?} overlaps {nb} {b:?}"
                );
            }
            for (k, r) in lay.rects.iter().enumerate().skip(1) {
                assert!(
                    !hit(*a, *r),
                    "{case} {sw}x{sh}: {na} {a:?} overlaps node {k} {r:?}"
                );
            }
        }
        if let Some(f) = c.footer {
            for (k, r) in lay.rects.iter().enumerate().skip(1) {
                assert!(
                    !hit(f, *r),
                    "{case} {sw}x{sh}: footer {f:?} overlaps node {k} {r:?}"
                );
            }
        }
        let texts: Vec<&str> = c.labels.iter().map(|(t, _)| *t).collect();
        assert!(
            texts.contains(&st.full) || texts.contains(&st.short),
            "{case} {sw}x{sh}: no indicator in {texts:?}"
        );
        if let Some(a) = st.alarm {
            assert!(texts.contains(&a), "{case} {sw}x{sh}: no alarm label");
        }
        c
    }

    const LONG: &str = "Patient intake and discharge summary";
    const CJK: &str = "患者受付と退院サマリー画面";

    fn generic(title: Option<&str>) -> String {
        let head = title.map_or(String::from("window\n"), |t| format!("window \"{t}\"\n"));
        format!("{head}  label \"Name\"\n  input \"Value\"\n  row\n    button \"Save\"\n    button \"Cancel\"\n")
    }

    const MONITOR: &str = "window \"Bedside\"\n  wave src=ecg_ii speed=25 color=ecg\n  vital src=spo2 lo=90\n  alarm_bar\n";
    const MONITOR_UNTITLED: &str =
        "window\n  wave src=ecg_ii speed=25 color=ecg\n  vital src=spo2 lo=90\n  alarm_bar\n";

    #[test]
    fn every_tier_every_document_has_a_collision_free_indicator() {
        let worst = format!("{FOOTER_TEXT}{FOOTER_DEMO}{FOOTER_SIM}");
        for state in [PersistState::Degraded, PersistState::RebootRequired] {
            for &(sw, sh) in &TIERS {
                for (case, src) in [
                    ("titled", generic(Some("Visitors"))),
                    ("untitled", generic(None)),
                    ("long-title", generic(Some(LONG))),
                    ("cjk-title", generic(Some(CJK))),
                ] {
                    let c = assert_clean(case, &src, sw, sh, "", status(state, false));
                    assert!(c.footer.is_none());
                }
                for (case, src) in [("monitor", MONITOR), ("monitor-untitled", MONITOR_UNTITLED)] {
                    // With the DEMO tag (the worst case the engine plans for)
                    // and without it (a live device: text + SIMULATED absent).
                    for footer in [worst.as_str(), FOOTER_TEXT] {
                        assert_clean(case, src, sw, sh, footer, status(state, true));
                    }
                }
            }
        }
    }

    /// The 640 px monitor (the review's case): the DEMO · SIMULATED tag stays
    /// whole on footer row 1; the indicator and the alarm label go right of a
    /// short title, or (untitled) to a second footer row.
    #[test]
    fn narrow_monitor_keeps_the_demo_tag_and_moves_the_labels() {
        let worst = format!("{FOOTER_TEXT}{FOOTER_DEMO}{FOOTER_SIM}");
        let st = Some(status(PersistState::Degraded, true));
        let run = |src: &str, sw: i32, sh: i32| {
            layout_with_status(&parse(src).unwrap(), sw, sh, DEV, true, &worst, st).1
        };
        let titled = run(MONITOR, 640, 480);
        let t = titled.footer_text.unwrap();
        assert!(t.x + t.w <= 640 - PAD, "the whole tag fits row 1");
        assert_eq!(titled.footer.unwrap().h, super::ui_layout::FOOTER_H);
        assert!(titled
            .labels
            .iter()
            .all(|(_, r)| r.y + r.h <= DEV.char_h * 3 + 16));
        let untitled = run(MONITOR_UNTITLED, 640, 480);
        assert_eq!(untitled.footer.unwrap().h, 2 * super::ui_layout::FOOTER_H);
        let t = untitled.footer_text.unwrap();
        assert!(untitled.labels.iter().all(|(_, r)| r.y > t.y + t.h));
        // 1920 px: everything on the footer's one row, the full text.
        let wide = run(MONITOR, 1920, 1080);
        assert_eq!(wide.footer.unwrap().h, super::ui_layout::FOOTER_H);
        assert_eq!(wide.labels[0].0, "STORAGE OFF - NOT SAVED");
        assert!(wide.labels[0].1.y > wide.footer.unwrap().y);
    }

    /// A healthy device pays nothing: the same rectangles as `layout_filled`
    /// and no labels, at every tier.
    #[test]
    fn healthy_device_layout_is_unchanged() {
        let worst = format!("{FOOTER_TEXT}{FOOTER_DEMO}{FOOTER_SIM}");
        for &(sw, sh) in &TIERS {
            for src in [generic(Some(CJK)), generic(None), String::from(MONITOR)] {
                let doc = parse(&src).unwrap();
                let (lay, c) = layout_with_status(&doc, sw, sh, DEV, true, &worst, None);
                assert_eq!(lay.rects, layout_filled(&doc, sw, sh, DEV).rects);
                assert!(c.labels.is_empty() && c.band_h == 0);
            }
        }
    }
}

// ── view3d widget (2026-11-28): parser, runtime and rasterizer ─────────────

mod view3d {
    use super::ui_layout::{layout, Metrics};
    use super::ui_markup::{parse, Kind, VIEW3D_MODELS};
    use super::ui_runtime::{App, Input};
    use super::ui_view3d::{builtin, cos_q14, parse_obj, render, sin_q14, Mesh, View, ONE};

    const DOC: &str =
        "window \"V\"\n  view3d #view model=cube h=300 yaw=0 pitch=0\n  button \"Go\"\n";

    fn app(src: &str) -> App {
        let doc = parse(src).expect("parses");
        let lay = layout(
            &doc,
            1280,
            720,
            Metrics {
                char_w: 8,
                char_h: 16,
            },
        );
        App::new(doc, lay)
    }

    fn key(code: u16) -> Input {
        Input::Key { code, ch: None }
    }

    /// Render into a w*h pixel buffer; every span must be inside the box.
    fn picture(mesh: &Mesh, view: View, w: i32, h: i32) -> Vec<u32> {
        let mut px = vec![0u32; (w * h) as usize];
        render(mesh, view, w, h, 0xFF40_80FF, |y, x0, x1, c| {
            assert!(y >= 0 && y < h, "row {y} outside 0..{h}");
            assert!(
                x0 >= 0 && x0 < x1 && x1 <= w,
                "span {x0}..{x1} outside 0..{w}"
            );
            assert_eq!(c >> 24, 0xFF, "opaque colours only");
            for x in x0..x1 {
                px[(y * w + x) as usize] = c;
            }
        });
        px
    }

    const FRONT: View = View {
        yaw: 30,
        pitch: 20,
        zoom: 100,
        wire: false,
    };

    fn covered(px: &[u32]) -> usize {
        px.iter().filter(|p| **p != 0).count()
    }

    #[test]
    fn parses_with_defaults_and_fallback_id() {
        let doc = parse("window\n  view3d\n").expect("bare view3d");
        assert_eq!(doc.nodes[1].kind, Kind::View3d);
        assert_eq!(doc.nodes[1].id, "view3d");
        let doc = parse("window\n  view3d \"Left knee\" model=torus spin=on style=wire\n").unwrap();
        assert_eq!(doc.nodes[1].id, "left_knee");
        assert_eq!(doc.nodes[1].attr("model"), Some("torus"));
        for bad in [
            "model=teapot",
            "zoom=10",
            "pitch=91",
            "h=20",
            "spin=yes",
            "on=draw",
        ] {
            assert!(
                parse(&format!("window\n  view3d #v {bad}\n")).is_err(),
                "{bad} accepted"
            );
        }
    }

    #[test]
    fn sine_table_is_symmetric_and_exact_at_the_axes() {
        assert_eq!(
            (sin_q14(0), sin_q14(90), sin_q14(180), sin_q14(270)),
            (0, 16384, 0, -16384)
        );
        assert_eq!((cos_q14(0), cos_q14(90), cos_q14(180)), (16384, 0, -16384));
        for d in -720..720 {
            assert_eq!(sin_q14(d), -sin_q14(-d));
            assert_eq!(sin_q14(d), sin_q14(d + 360));
            let (s, c) = (i64::from(sin_q14(d)), i64::from(cos_q14(d)));
            let unit = s * s + c * c;
            assert!(
                (unit - (1 << 28)).abs() < 1 << 15,
                "sin2+cos2 at {d}: {unit}"
            );
        }
        assert_eq!(sin_q14(i32::MAX), sin_q14(i32::MAX.rem_euclid(360)));
        let _ = cos_q14(i32::MIN);
    }

    #[test]
    fn every_builtin_model_is_a_valid_mesh_inside_the_unit_sphere() {
        for name in VIEW3D_MODELS {
            let m = builtin(name).unwrap_or_else(|| panic!("no builtin {name}"));
            assert!(m.tris.len() >= 6, "{name}");
            for t in &m.tris {
                assert!(t.iter().all(|&i| usize::from(i) < m.verts.len()), "{name}");
                assert!(
                    t[0] != t[1] && t[1] != t[2] && t[0] != t[2],
                    "{name}: degenerate {t:?}"
                );
            }
            let mut far = 0i64;
            for v in &m.verts {
                far = far.max(v.iter().map(|&c| i64::from(c) * i64::from(c)).sum());
            }
            let one = i64::from(ONE);
            assert!(far <= one * one, "{name} leaves the unit sphere");
            assert!(far >= one * one * 64 / 100, "{name} is too small to see");
        }
        assert!(builtin("teapot").is_none());
    }

    #[test]
    fn solid_models_fill_the_box_centre_and_stay_inside_it() {
        for name in VIEW3D_MODELS {
            let m = builtin(name).unwrap();
            let px = picture(&m, FRONT, 200, 160);
            let n = covered(&px);
            assert!(n > 3000 && n < 200 * 160 * 80 / 100, "{name}: {n} px");
            // The corners stay background at zoom 100.
            assert_eq!(px[0], 0, "{name}");
            assert_eq!(px[px.len() - 1], 0, "{name}");
            // Deterministic: the same inputs give the same picture.
            assert_eq!(px, picture(&m, FRONT, 200, 160), "{name}");
        }
        // The torus has a hole: looking down its axis the centre is empty.
        let top = View {
            yaw: 0,
            pitch: 90,
            zoom: 100,
            wire: false,
        };
        let px = picture(&builtin("torus").unwrap(), top, 200, 200);
        assert_eq!(px[100 * 200 + 100], 0, "torus hole is filled");
        assert_ne!(px[100 * 200 + 100 + 60], 0, "torus ring is missing");
    }

    #[test]
    fn sphere_is_lit_from_the_upper_left() {
        let px = picture(
            &builtin("sphere").unwrap(),
            View {
                yaw: 0,
                pitch: 0,
                zoom: 100,
                wire: false,
            },
            200,
            200,
        );
        let luma = |x: usize, y: usize| {
            let c = px[y * 200 + x];
            assert_ne!(c, 0, "({x},{y}) is not on the sphere");
            ((c >> 16) & 0xFF) + ((c >> 8) & 0xFF) + (c & 0xFF)
        };
        assert!(
            luma(70, 70) > luma(130, 130),
            "upper left must be brighter than lower right"
        );
        // Nothing is black: the ambient term keeps the dark side readable.
        assert!(luma(150, 150) > 100);
    }

    #[test]
    fn rotation_zoom_and_wire_change_the_picture() {
        let m = builtin("cube").unwrap();
        let base = picture(&m, FRONT, 200, 160);
        let turned = picture(&m, View { yaw: 75, ..FRONT }, 200, 160);
        assert_ne!(base, turned);
        let near = picture(&m, View { zoom: 200, ..FRONT }, 200, 160);
        assert!(covered(&near) > covered(&base) * 2);
        let wire = picture(
            &m,
            View {
                wire: true,
                ..FRONT
            },
            200,
            160,
        );
        let w = covered(&wire);
        assert!(w > 300 && w < covered(&base) / 2, "wire {w}");
        // Extreme views clip instead of escaping the box (asserted per span).
        for view in [
            View {
                yaw: 0,
                pitch: 0,
                zoom: 400,
                wire: false,
            },
            View {
                yaw: 0,
                pitch: 0,
                zoom: 400,
                wire: true,
            },
            View {
                yaw: i32::MAX,
                pitch: i32::MIN,
                zoom: i32::MAX,
                wire: false,
            },
        ] {
            let _ = picture(&m, view, 37, 400);
            let _ = picture(&m, view, 1, 1);
        }
        render(&m, FRONT, 0, 100, 0, |_, _, _, _| {
            panic!("drew into an empty box")
        });
        render(&m, FRONT, 100, -5, 0, |_, _, _, _| {
            panic!("drew into an empty box")
        });
    }

    #[test]
    fn hostile_meshes_never_panic() {
        let m = Mesh {
            verts: vec![[i32::MAX, i32::MIN, 0], [0, 0, 0], [5, 5, 5]],
            tris: vec![[0, 1, 2], [0, 0, 0], [7, 8, 9], [1, 1, 2]],
        };
        let _ = picture(&m, FRONT, 64, 64);
        let _ = picture(
            &m,
            View {
                wire: true,
                ..FRONT
            },
            64,
            64,
        );
        let empty = Mesh {
            verts: vec![],
            tris: vec![],
        };
        assert_eq!(covered(&picture(&empty, FRONT, 64, 64)), 0);
    }

    const TETRA: &str = "# a tetrahedron\no t\nv 0 0 0\nv 10.5 0 0\nv 0 1e1 0\nv 0 0 -10\nvn 0 0 1\nf 1 2 3\nf 1/1/1 2/2/1 4/3/1\nf -4 -2 -1\nf 2 3 4\n";

    #[test]
    fn obj_text_parses_centres_and_scales() {
        let m = parse_obj(TETRA).expect("tetrahedron");
        assert_eq!((m.verts.len(), m.tris.len()), (4, 4));
        assert_eq!(m.tris[2], [0, 2, 3], "negative indices count from the end");
        let far = m
            .verts
            .iter()
            .map(|v| v.iter().map(|&c| i64::from(c) * i64::from(c)).sum::<i64>())
            .max()
            .unwrap();
        let one = i64::from(ONE);
        assert!(
            far <= one * one && far > one * one * 85 / 100,
            "radius^2 {far}"
        );
        assert!(covered(&picture(&m, FRONT, 120, 120)) > 500);
        // A quad is fanned into two triangles.
        let q = parse_obj("v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf 1 2 3 4\n").unwrap();
        assert_eq!(q.tris, [[0, 1, 2], [0, 2, 3]]);
        for (text, code) in [
            ("", "obj-empty"),
            ("v 0 0 0\nv 1 0 0\nv 0 1 0\n", "obj-empty"),
            ("v 0 0\nf 1 1 1\n", "obj-bad-vertex"),
            ("v 0 0 nan\n", "obj-bad-vertex"),
            ("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2\n", "obj-bad-face"),
            ("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 9\n", "obj-bad-face"),
            ("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 0 1 2\n", "obj-bad-face"),
            ("v 0 0 0\nv 1 0 0\nv 0 1 0\nf a b c\n", "obj-bad-face"),
        ] {
            assert_eq!(parse_obj(text), Err(code), "{text:?}");
        }
        let huge = "v 0 0 0\n".repeat(5000);
        assert_eq!(parse_obj(&huge), Err("obj-too-large"));
        // Absurd magnitudes saturate instead of overflowing.
        assert!(parse_obj("v 1e-2147483648 0 0\nv 1e2147483647 0 0\nv 0 1 0\nf 1 2 3\n").is_ok());
        let m =
            parse_obj("v 1e30 0 0\nv -99999999999999999999 0 0\nv 0 1e-30 0\nf 1 2 3\n").unwrap();
        let _ = picture(&m, FRONT, 64, 64);
    }

    #[test]
    fn keys_rotate_tilt_and_zoom_the_focused_view() {
        let mut a = app(DOC);
        assert_eq!(a.focus(), Some(1), "the view takes focus");
        assert_eq!(a.get("view").as_deref(), Some("0,0,100"));
        a.take_dirty();
        a.feed(key(77)); // RIGHT
        assert_eq!(a.get("view").as_deref(), Some("15,0,100"));
        assert_eq!(a.take_dirty(), [1], "only the view is redrawn");
        a.feed(key(75));
        a.feed(key(75)); // LEFT twice: wraps below zero
        assert_eq!(a.get("view").as_deref(), Some("345,0,100"));
        for _ in 0..9 {
            a.feed(key(72)); // UP: clamps at the pole
        }
        assert_eq!(a.get("view").as_deref(), Some("345,90,100"));
        a.feed(key(80)); // DOWN tilts, it does not leave the view
        assert_eq!(a.focus(), Some(1));
        assert_eq!(a.get("view").as_deref(), Some("345,75,100"));
        a.feed(Input::Key {
            code: 0,
            ch: Some('+'),
        });
        a.feed(Input::Key {
            code: 0,
            ch: Some('+'),
        });
        a.feed(Input::Key {
            code: 0,
            ch: Some('-'),
        });
        assert_eq!(a.get("view").as_deref(), Some("345,75,120"));
        // The evdev arrow codes a virtio / USB keyboard sends work too.
        a.feed(key(106));
        a.feed(key(105));
        a.feed(key(103));
        a.feed(key(108));
        assert_eq!(a.get("view").as_deref(), Some("345,75,120"));
        a.feed(key(106));
        a.feed(key(105));
        a.feed(key(15)); // TAB still moves on
        assert_eq!(a.focus(), Some(2));
        a.feed(key(77));
        assert_eq!(
            a.get("view").as_deref(),
            Some("345,75,120"),
            "unfocused view ignores keys"
        );
    }

    #[test]
    fn set_commands_and_their_refusals() {
        let mut a = app(DOC);
        for (cmd, shown) in [
            ("right", "15,0,100"),
            ("up", "15,15,100"),
            ("in", "15,15,120"),
            ("out", "15,15,100"),
            ("yaw=-90", "270,15,100"),
            ("pitch=-45", "270,-45,100"),
            ("zoom=250", "270,-45,250"),
            ("wire", "270,-45,250"),
            ("solid", "270,-45,250"),
            ("model=torus", "270,-45,250"),
            ("reset", "0,0,100"),
        ] {
            assert_eq!(a.set("view", cmd), Ok(()), "{cmd}");
            assert_eq!(a.get("view").as_deref(), Some(shown), "{cmd}");
        }
        // `reset` restores the view, not the model.
        let torus = builtin("torus").unwrap();
        assert_eq!(a.view3d(1).unwrap().1, &torus);
        for cmd in [
            "",
            "sideways",
            "yaw=abc",
            "yaw=361",
            "pitch=91",
            "zoom=24",
            "model=teapot",
            "obj:",
            "obj:v 0 0\n",
        ] {
            assert_eq!(a.set("view", cmd), Err("bad-value"), "{cmd:?}");
        }
        assert_eq!(
            a.get("view").as_deref(),
            Some("0,0,100"),
            "a refused command changes nothing"
        );
        // A script's own mesh replaces the builtin and survives `reset`.
        assert_eq!(a.set("view", &format!("obj:{TETRA}")), Ok(()));
        assert_eq!(a.view3d(1).unwrap().1.verts.len(), 4);
        a.set("view", "reset").unwrap();
        assert_eq!(a.view3d(1).unwrap().1.verts.len(), 4);
        a.set("view", "model=cube").unwrap();
        assert_eq!(a.view3d(1).unwrap().1, &builtin("cube").unwrap());
        assert!(a.view3d(0).is_none() && a.view3d(2).is_none() && a.view3d(99).is_none());
        // Not part of the saved form record.
        assert_eq!(a.record_json(), "{}");
    }

    #[test]
    fn spin_advances_with_the_clock_and_stops_on_command() {
        let mut a = app("window\n  view3d #view yaw=0 pitch=0 spin=on\n");
        a.take_dirty();
        a.feed(Input::Tick { now_ms: 50_000 }); // first tick is the baseline
        assert_eq!(a.get("view").as_deref(), Some("0,0,100"));
        assert!(a.take_dirty().is_empty());
        a.feed(Input::Tick { now_ms: 50_010 }); // under one degree
        assert!(a.take_dirty().is_empty());
        a.feed(Input::Tick { now_ms: 50_060 }); // 60 ms = 2 degrees, 10 ms kept
        assert_eq!(a.get("view").as_deref(), Some("2,0,100"));
        assert_eq!(a.take_dirty(), [1]);
        a.feed(Input::Tick { now_ms: 50_075 });
        assert_eq!(a.get("view").as_deref(), Some("3,0,100"));
        a.feed(Input::Tick { now_ms: 59_075 }); // a full turn later
        assert_eq!(a.get("view").as_deref(), Some("3,0,100"));
        a.set("view", "stop").unwrap();
        a.feed(Input::Tick { now_ms: 70_000 });
        assert_eq!(a.get("view").as_deref(), Some("3,0,100"));
        // Restarting does not jump by the time it stood still.
        a.set("view", "spin").unwrap();
        a.feed(Input::Tick { now_ms: 90_000 });
        assert_eq!(a.get("view").as_deref(), Some("3,0,100"));
        a.feed(Input::Tick { now_ms: 90_025 });
        assert_eq!(a.get("view").as_deref(), Some("4,0,100"));
        // The clock wrapping does not stall or jump the spin.
        let mut a = app("window\n  view3d #view yaw=0 pitch=0 spin=on\n");
        a.feed(Input::Tick {
            now_ms: u32::MAX - 10,
        });
        a.feed(Input::Tick { now_ms: 39 }); // 50 ms across the wrap
        assert_eq!(a.get("view").as_deref(), Some("2,0,100"));
    }

    #[test]
    fn drag_rotates_only_a_grabbed_view() {
        let mut a = app("window\n  view3d #view yaw=0 pitch=0 spin=on h=300\n  button \"Go\"\n");
        let r = a.layout().rects[1];
        let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
        assert!(!a.dragging());
        // A drag with no press on the view does nothing.
        a.feed(Input::Drag { x: cx + 50, y: cy });
        assert_eq!(a.get("view").as_deref(), Some("0,0,100"));
        a.feed(Input::Press { x: cx, y: cy });
        assert!(a.dragging());
        // Taking hold stops the spin.
        a.feed(Input::Tick { now_ms: 1000 });
        a.feed(Input::Tick { now_ms: 5000 });
        assert_eq!(a.get("view").as_deref(), Some("0,0,100"));
        a.feed(Input::Drag {
            x: cx + 41,
            y: cy - 20,
        }); // 2 px per degree
        assert_eq!(a.get("view").as_deref(), Some("20,-10,100"));
        a.feed(Input::Drag {
            x: cx + 42,
            y: cy - 20,
        }); // the odd pixel was kept
        assert_eq!(a.get("view").as_deref(), Some("21,-10,100"));
        a.feed(Input::Drag {
            x: cx + 42,
            y: cy + 4000,
        }); // pitch clamps
        assert_eq!(a.get("view").as_deref(), Some("21,90,100"));
        a.feed(Input::Drag {
            x: i32::MAX,
            y: i32::MIN,
        });
        a.feed(Input::Release);
        assert!(!a.dragging());
        let held = a.get("view");
        a.feed(Input::Drag { x: cx - 300, y: cy });
        assert_eq!(
            a.get("view"),
            held,
            "released view does not follow the pointer"
        );
        // A press elsewhere never grabs.
        let b = a.layout().rects[2];
        a.feed(Input::Press {
            x: b.x + 2,
            y: b.y + 2,
        });
        assert!(!a.dragging());
    }

    /// A convex solid shows only its front faces, and a cube has at most
    /// three of them: a fourth shade in the picture is a hidden face drawn
    /// over a visible one (the "missing triangles" of 2026-11-28, when the
    /// faces were ordered by centroid depth alone).
    #[test]
    fn convex_solids_never_show_a_hidden_face() {
        let cube = builtin("cube").unwrap();
        for yaw in (0..360).step_by(5) {
            for pitch in (-85..=85).step_by(5) {
                let view = View {
                    yaw,
                    pitch,
                    zoom: 100,
                    wire: false,
                };
                let px = picture(&cube, view, 200, 160);
                let mut shades: Vec<u32> = px.iter().copied().filter(|p| *p != 0).collect();
                shades.sort_unstable();
                // The two triangles of one flat face may differ by a step
                // of the 8-bit shade (integer normals): one face all the same.
                shades.dedup_by(|now, kept| (*now & 0xFF).abs_diff(*kept & 0xFF) <= 2);
                assert!(
                    shades.len() <= 3,
                    "yaw {yaw} pitch {pitch}: {} shades on a cube",
                    shades.len()
                );
            }
        }
    }

    /// The generated surfaces by name, and the span API: since 2026-12-13
    /// `render_surface` is `render` for every surface (the textured models
    /// are drawn through `prepare`, see `view3d_records_tests`), and a
    /// wireframe view is the plain wireframe.
    #[test]
    fn span_api_is_flat_for_every_surface() {
        use super::ui_view3d::{render_surface, surface_of, Surface};
        assert_eq!(surface_of("bladder"), Surface::Tissue);
        assert_eq!(surface_of("colon"), Surface::Lining);
        assert_eq!(surface_of("torus"), Surface::Flat);
        let mesh = builtin("bladder").unwrap();
        let (w, h) = (360, 360);
        for view in [
            FRONT,
            View {
                wire: true,
                ..FRONT
            },
        ] {
            let mut a = Vec::new();
            render_surface(
                &mesh,
                view,
                w,
                h,
                0xFF40_80FF,
                Surface::Tissue,
                |y, x0, x1, c| {
                    a.push((y, x0, x1, c));
                },
            );
            let mut b = Vec::new();
            render(&mesh, view, w, h, 0xFF40_80FF, |y, x0, x1, c| {
                b.push((y, x0, x1, c))
            });
            assert_eq!(a, b);
        }
    }

    /// Every builtin is a closed surface, so its picture has no holes: on
    /// each row the covered pixels are one run (two for the torus, whose
    /// hole is real).
    #[test]
    fn closed_models_have_no_holes() {
        for name in VIEW3D_MODELS {
            let mesh = builtin(name).unwrap();
            // The colon is an open, bent tube: seen from outside (the flat
            // render) it is not a closed convex outline.
            if *name == "colon" {
                continue;
            }
            let max_runs = if *name == "torus" { 2 } else { 1 };
            for yaw in (0..360).step_by(15) {
                for pitch in (-75..=75).step_by(15) {
                    let view = View {
                        yaw,
                        pitch,
                        zoom: 100,
                        wire: false,
                    };
                    let (w, h) = (240, 200);
                    let px = picture(&mesh, view, w, h);
                    for y in 0..h {
                        let row = &px[(y * w) as usize..((y + 1) * w) as usize];
                        let runs = row
                            .iter()
                            .zip(core::iter::once(&0).chain(row.iter()))
                            .filter(|(now, before)| **now != 0 && **before == 0)
                            .count();
                        assert!(
                            runs <= max_runs,
                            "{name} yaw {yaw} pitch {pitch} row {y}: {runs} runs"
                        );
                    }
                }
            }
        }
    }
}

/// Font library (2026-11-28): the `font=` attribute and the rule that keeps
/// windows with medical widgets on the builtin font.
mod fonts {
    use super::ui_markup::{parse, window_is_medical};

    #[test]
    fn font_attr_accepted() {
        let doc =
            parse("window \"A\" font=inter\n  label \"x\" font=jetbrains-mono\n").expect("parses");
        assert_eq!(doc.nodes[0].attr("font"), Some("inter"));
        assert_eq!(doc.nodes[1].attr("font"), Some("jetbrains-mono"));
    }

    #[test]
    fn font_attr_rejected() {
        for bad in ["Inter", "a_b", "abcdefghijklmnopqrstuvwx", "inter.bold"] {
            let src = format!("window \"A\"\n  label \"x\" font={bad}\n");
            let err = parse(&src).expect_err(bad);
            assert_eq!(err.code, "bad-value", "{bad}");
        }
    }

    #[test]
    fn font_on_vital_window_is_medical() {
        let plain = parse("window \"Form\" font=inter\n  label \"Name\"\n  input #n\n").unwrap();
        assert!(!window_is_medical(&plain));
        let vitals =
            parse("window \"Bed\" font=inter\n  row\n    vital src=hr lo=50 hi=120\n").unwrap();
        assert!(window_is_medical(&vitals));
        let alarm = parse("window \"Bed\"\n  alarm_bar\n").unwrap();
        assert!(window_is_medical(&alarm));
        let wave = parse("window \"Bed\"\n  wave src=ecg_ii\n").unwrap();
        assert!(window_is_medical(&wave));
        // A 3D view or a barcode is not a medical widget.
        let view = parse("window \"V\"\n  barcode \"x\" format=qr\n").unwrap();
        assert!(!window_is_medical(&view));
    }
}

/// Final review 2026-11-28: a wrapped label drawn in a font pack was broken
/// into lines by 8-px cells but cut by the pack's real widths, so words in
/// the MIDDLE of a paragraph vanished.  The wrap takes the width function.
mod wrap_by_width {
    use super::ui_layout::wrap_text_by;

    #[test]
    fn wrap_follows_the_given_width_and_keeps_every_word() {
        let text = "ALPHA BRAVO CHARLIE DELTA ECHO FOXTROT GOLF HOTEL";
        // A face 25% wider than the 8-px cells the layout assumes.
        let wide = |t: &str| i32::try_from(t.chars().count()).unwrap() * 10;
        let lines = wrap_text_by(text, 200, wide);
        assert!(lines.len() > 1);
        for l in &lines {
            assert!(wide(l) <= 200, "line {l:?} is wider than the box");
        }
        assert_eq!(lines.join(" "), text, "no word may be dropped or cut");
    }

    #[test]
    fn a_word_wider_than_the_line_is_cut_at_a_character() {
        let w = |t: &str| i32::try_from(t.chars().count()).unwrap() * 10;
        let lines = wrap_text_by("ABCDEFGHIJ", 40, w);
        assert_eq!(lines, vec!["ABCD", "EFGH", "IJ"]);
        assert_eq!(wrap_text_by("", 40, w), vec![""]);
    }
}

// ── `on=set:` (2026-11-28): one widget drives another, no Python ───────────

#[test]
fn set_action_parses_target_and_text() {
    let doc = parse(&win(&[
        "view3d #view h=200",
        "select #model \"Model\" options=\"cube,torus\" on=set:view:model={value}",
        "button #left \"<\" on=set:view:left",
        // A forward reference is fine: ids resolve after the whole document.
        "button #say \"Say\" on=set:out:a:b=c",
        "label #out \"-\"",
    ]))
    .unwrap();
    let h = |id: &str| doc.handler(doc.find(id).unwrap());
    assert_eq!(
        h("model"),
        Some(Handler::Set {
            target: "view",
            text: "model={value}"
        })
    );
    assert_eq!(
        h("left"),
        Some(Handler::Set {
            target: "view",
            text: "left"
        })
    );
    // The text is everything after the second ':', unchanged.
    assert_eq!(
        h("say"),
        Some(Handler::Set {
            target: "out",
            text: "a:b=c"
        })
    );
}

#[test]
fn set_action_errors() {
    bad(&["button #a \"A\" on=set:nope:x"], "set-target");
    bad(&["button #a \"A\" on=set:a:x"], "set-target");
    bad(&["label #l \"x\"", "button #a \"A\" on=set:l:"], "bad-set");
    bad(&["label #l \"x\"", "button #a \"A\" on=set::x"], "bad-set");
    bad(&["label #l \"x\"", "button #a \"A\" on=set:l"], "bad-set");
    bad(
        &["label #l \"x\"", "button #a \"A\" on=set:Bad-Id:x"],
        "bad-set",
    );
    bad(
        &["label #l \"x\"", "button #a \"A\" on=set:l:{value}"],
        "set-value",
    );
    // A canvas handler is Python only.
    bad(
        &["label #l \"x\"", "canvas #c h=100 on=set:l:x"],
        "bad-handler",
    );
    // The error is reported on the widget's own line.
    assert_eq!(
        code("window\n  label #l \"x\"\n  button #a \"A\" on=set:nope:x\n"),
        (3, "set-target")
    );
}

mod set_action {
    use super::ui_runtime::{App, Input};
    use super::*;

    fn app(src: &str) -> App {
        let doc = parse(src).expect("parses");
        let lay = layout(
            &doc,
            1280,
            720,
            Metrics {
                char_w: 8,
                char_h: 16,
            },
        );
        App::new(doc, lay)
    }

    /// Press the widget `id`; the actions the engine would get.
    fn press(a: &mut App, id: &str) -> Vec<ui_runtime::Action> {
        let idx = a.doc().find(id).expect("id");
        let r = a.layout().rects[idx];
        a.feed(Input::Press {
            x: r.x + r.w / 2,
            y: r.y + r.h / 2,
        })
    }

    #[test]
    fn set_action_button_updates_label() {
        let mut a = app("window\n  label #out \"-\"\n  button \"Low\" on=set:out:Low\n  button #hi \"High\" on=\"set:out:Very high\"\n");
        assert_eq!(press(&mut a, "low"), vec![]);
        assert_eq!(a.get("out").as_deref(), Some("Low"));
        assert_eq!(press(&mut a, "hi"), vec![]);
        assert_eq!(a.get("out").as_deref(), Some("Very high"));
    }

    #[test]
    fn set_action_value_placeholder() {
        let mut a = app("window\n  label #out \"-\"\n  select #color options=\"red,green,blue\" on=set:out:{value}\n  toggle #t \"T\" on=set:out:t={value}\n  select #two options=\"a,b\" on=set:out:{value}/{value}\n  input #name \"Name\" on=set:out:{value}\n");
        assert_eq!(press(&mut a, "color"), vec![]);
        assert_eq!(a.get("out").as_deref(), Some("green"));
        press(&mut a, "t");
        assert_eq!(a.get("out").as_deref(), Some("t=on"));
        press(&mut a, "t");
        assert_eq!(a.get("out").as_deref(), Some("t=off"));
        press(&mut a, "two");
        assert_eq!(a.get("out").as_deref(), Some("b/b"));
        // ENTER in an input: an empty value is passed through as it is.
        a.focus_id("name").unwrap();
        assert_eq!(a.feed(Input::Key { code: 28, ch: None }), vec![]);
        assert_eq!(a.get("out").as_deref(), Some(""));
    }

    #[test]
    fn set_action_does_not_chain() {
        let mut a = app("window\n  label #out \"-\"\n  toggle #a \"A\" on=set:b:on\n  toggle #b \"B\" on=set:out:fired\n");
        assert_eq!(press(&mut a, "a"), vec![]);
        assert_eq!(a.get("b").as_deref(), Some("on"));
        assert_eq!(a.get("out").as_deref(), Some("-"));
    }

    #[test]
    fn set_action_bad_runtime_value_is_ignored() {
        let mut a = app("window\n  label #out \"-\"\n  gauge #g \"G\" value=40\n  button #bad \"Bad\" on=set:g:abc\n  button #good \"Good\" on=set:g:70\n");
        let before = a.get("g");
        assert_eq!(press(&mut a, "bad"), vec![]);
        assert_eq!(a.get("g"), before);
        assert_eq!(press(&mut a, "good"), vec![]);
        assert_eq!(a.get("g").as_deref(), Some("70"));
    }

    #[test]
    fn set_action_drives_a_view3d() {
        let mut a = app("window\n  view3d #view yaw=0 pitch=0 h=300\n  button #right \">\" on=set:view:right\n  toggle #wire \"Wire\" on=set:view:wire={value}\n  select #model options=\"cube,torus\" on=set:view:model={value}\n");
        let v = a.doc().find("view").unwrap();
        press(&mut a, "right");
        assert_eq!(a.get("view").as_deref(), Some("15,0,100"));
        press(&mut a, "wire");
        assert!(a.view3d(v).unwrap().0.wire);
        press(&mut a, "wire");
        assert!(!a.view3d(v).unwrap().0.wire);
        press(&mut a, "model");
        let torus = ui_view3d::builtin("torus").unwrap();
        assert_eq!(a.view3d(v).unwrap().1, &torus);
    }

    #[test]
    fn camera_takes_frames_only_through_set_frame() {
        let mut a = app("window\n  camera #cam h=200\n  label #l \"x\"\n");
        let c = a.doc().find("cam").unwrap();
        assert!(a.frame(c).is_none());
        let px = vec![10u8; 6 * 4 * 3];
        assert_eq!(a.set_frame("cam", &px, 6, 4, 3), Ok(()));
        assert_eq!((a.frame(c).unwrap().w, a.frame(c).unwrap().h), (6, 4));
        let first = a.frame(c).unwrap().serial;
        assert_eq!(a.set_frame("cam", &[7u8; 2 * 2], 2, 2, 1), Ok(()));
        assert_eq!(a.frame(c).unwrap().serial, first + 1);
        // Wrong byte count, wrong channels, not a camera, unknown id.
        assert_eq!(a.set_frame("cam", &px, 5, 4, 3), Err("bad-value"));
        assert_eq!(a.set_frame("cam", &px, 6, 4, 2), Err("bad-value"));
        assert_eq!(a.set_frame("l", &px, 6, 4, 3), Err("bad-kind"));
        assert_eq!(a.set_frame("nope", &px, 6, 4, 3), Err("no-such-id"));
        // A refused frame leaves the last good one in place.
        assert_eq!((a.frame(c).unwrap().w, a.frame(c).unwrap().h), (2, 2));
        // The only text command is `clear`.
        assert_eq!(a.set("cam", "stretch"), Err("bad-value"));
        assert_eq!(a.set("cam", "clear"), Ok(()));
        assert!(a.frame(c).is_none());
    }

    /// An interpreter reset overwrites what a window holds before its memory
    /// is freed (2026-12-24, app medical access): typed text, rows, drawings,
    /// pictures and the document itself.
    #[test]
    fn forget_values_empties_what_a_script_or_person_put_in() {
        let mut a = app(
            "window\n  input #name \"Name\"\n  label #who \"Nobody\"\n  camera #cam src=hdmi h=200\n",
        );
        a.set("name", "Miller").unwrap();
        a.set("who", "Miller, bed 2").unwrap();
        a.set("cam", "overlay:text 10 10 #fff 2 Miller").unwrap();
        assert_eq!(a.get("name").as_deref(), Some("Miller"));
        let (n, w, c) = (
            a.doc().find("name").unwrap(),
            a.doc().find("who").unwrap(),
            a.doc().find("cam").unwrap(),
        );
        a.forget_values();
        assert_eq!(a.value_at(n), "");
        assert_eq!(a.value_at(w), "");
        assert!(a.overlay(c).is_none());
        assert!(a.doc().nodes.iter().all(|n| n.text.is_empty()));
    }

    #[test]
    fn camera_overlay_is_set_replaced_and_removed_by_text() {
        let mut a = app("window\n  camera #cam src=hdmi h=200\n  label #l \"x\"\n");
        let c = a.doc().find("cam").unwrap();
        assert!(a.overlay(c).is_none());
        a.take_dirty();
        assert_eq!(
            a.set(
                "cam",
                "overlay:rect 100 100 300 200 #f80 3\ntext 100 60 #fff 2 Polyp 0.92"
            ),
            Ok(())
        );
        assert_eq!(a.overlay(c).unwrap().shapes.len(), 2);
        // The widget is redrawn, and only it.
        assert_eq!(a.take_dirty(), [c]);
        // A refused description keeps the drawing that was there.
        assert_eq!(a.set("cam", "overlay:circle 1 2 3"), Err("bad-value"));
        assert_eq!(a.overlay(c).unwrap().shapes.len(), 2);
        assert_eq!(a.set("cam", "overlay:line 0 0 1000 1000"), Ok(()));
        assert_eq!(a.overlay(c).unwrap().shapes.len(), 1);
        // `clear` drops a pushed picture, never the drawing.
        assert_eq!(a.set("cam", "clear"), Ok(()));
        assert!(a.overlay(c).is_some());
        assert_eq!(a.set("cam", "overlay:"), Ok(()));
        assert!(a.overlay(c).is_none());
        // The document's own drawing is there from the start; a script
        // replaces it like any other.
        let b = app("window\n  camera #c src=live overlay=\"rect 0 0 500 500 #f80;text 10 10 #fff 2 A b\"\n");
        let c = b.doc().find("c").unwrap();
        assert_eq!(b.overlay(c).unwrap().shapes.len(), 2);
        let b = app("window\n  camera #c overlay=\"circle 1\"\n");
        assert!(b.overlay(b.doc().find("c").unwrap()).is_none());
        // `src` takes only its two words.
        assert!(parse("window\n  camera src=live\n").is_ok());
        assert!(parse("window\n  camera src=usb9\n").is_err());
        assert!(parse("window\n  camera h=2160\n").is_ok());
        assert!(parse("window\n  camera h=2161\n").is_err());
    }

    #[test]
    fn camera_is_not_focusable_and_takes_no_events() {
        let mut a = app("window\n  camera #cam\n  button #b \"B\"\n");
        a.set_frame("cam", &[1u8; 3], 1, 1, 3).unwrap();
        // Tab goes straight to the button: the camera never takes focus.
        a.feed(Input::Key { code: 15, ch: None });
        assert_eq!(a.focus(), a.doc().find("b"));
    }

    #[test]
    fn view3d_spin_wire_value_commands() {
        let mut a = app("window\n  view3d #view yaw=0 pitch=0 spin=on\n");
        a.feed(Input::Tick { now_ms: 0 });
        assert_eq!(a.set("view", "spin=off"), Ok(()));
        a.feed(Input::Tick { now_ms: 2000 });
        a.feed(Input::Tick { now_ms: 4000 });
        assert_eq!(a.get("view").as_deref(), Some("0,0,100"));
        assert_eq!(a.set("view", "spin=on"), Ok(()));
        a.feed(Input::Tick { now_ms: 6000 });
        a.feed(Input::Tick { now_ms: 8000 });
        assert_ne!(a.get("view").as_deref(), Some("0,0,100"));
        assert_eq!(a.set("view", "wire=on"), Ok(()));
        assert!(a.view3d(1).unwrap().0.wire);
        assert_eq!(a.set("view", "wire=off"), Ok(()));
        assert!(!a.view3d(1).unwrap().0.wire);
        assert_eq!(a.set("view", "spin=maybe"), Err("bad-value"));
        assert_eq!(a.set("view", "wire=maybe"), Err("bad-value"));
    }
}

mod set_action_script {
    use super::nxui_script::nxui_script_problem;

    fn script(doc: &str, py: &str) -> Vec<u8> {
        format!("import ui\napp = ui.load('''\n{doc}''')\n{py}app.run()\n").into_bytes()
    }

    const VIEW: &str =
        "window \"V\"\n  view3d #view h=200\n  button #left \"<\" on=set:view:left\n";

    #[test]
    fn set_only_script_needs_no_python() {
        assert_eq!(nxui_script_problem(&script(VIEW, "")), None);
    }

    #[test]
    fn set_widget_with_python_handler_is_named() {
        let p = nxui_script_problem(&script(
            VIEW,
            "@app.on('left')\ndef left(ev):\n    app.set('view', 'left')\n",
        ))
        .expect("a dead handler");
        assert!(
            p.contains("'left'") && p.contains("on=set:view:left"),
            "{p}"
        );
        assert!(p.contains("delete the left function"), "{p}");
    }

    #[test]
    fn set_errors_tell_the_model_how_to_fix_them() {
        let p = nxui_script_problem(&script(
            "window \"V\"\n  label #out \"-\"\n  button \"Go\" on=set:display:hi\n",
            "",
        ))
        .expect("unknown target");
        assert!(p.contains("set-target"), "{p}");
        assert!(
            p.contains("on=set:<id>:<text>") && p.contains("another widget"),
            "{p}"
        );
        // The generic missing-handler hint does not offer `set:`: the
        // synthesis prompt does not teach it (host eval 2026-11-28).
        let p = nxui_script_problem(&script(
            "window \"V\"\n  label #out \"-\"\n  button \"Go\"\n",
            "",
        ))
        .expect("missing handler");
        assert!(!p.contains("set:"), "{p}");
    }
}

// ── `on=set:` final review (2026-11-28) ─────────────────────────────────────

#[test]
fn set_action_review_refusals() {
    // An `events` bar is pressed through the medical path, which never ran
    // a `set:`: refuse it instead of accepting a dead action.
    bad(
        &[
            "label #status \"x\"",
            "events options=\"Intubation,Incision\" on=set:status:marked",
        ],
        "bad-handler",
    );
    // A container holds nothing to set.
    bad(&["row #r", "button \"B\" on=set:r:x"], "set-target");
    bad(&["col #c", "toggle \"T\" on=set:c:{value}"], "set-target");
    // A password must not be copied into another widget in clear.
    bad(
        &[
            "label #out \"-\"",
            "input #pw \"PIN\" kind=password on=set:out:{value}",
        ],
        "set-value",
    );
    ok(&[
        "label #out \"-\"",
        "input #pw \"PIN\" kind=password on=set:out:entered",
    ]);
}

#[test]
fn set_widget_dead_handler_advice_keeps_the_set() {
    let body = "import ui\napp = ui.load('''\nwindow \"V\"\n  view3d #view h=200\n  button #left \"<\" on=set:view:left\n''')\n@app.on('left')\ndef left(ev):\n    app.set('view', 'left')\napp.run()\n";
    let p = nxui_script::nxui_script_problem(body.as_bytes()).expect("dead handler");
    assert!(p.contains("delete the left function"), "{p}");
    assert!(!p.contains("remove that on="), "{p}");
}

// ── `on=say:` / `on=listen:` (2026-12-02): speech from a document ─────────

#[test]
fn speech_actions_parse() {
    let doc = parse(&win(&[
        "input #name \"Name\"",
        "button #ask \"Speak name\" on=listen:name",
        "button #read \"Read back\" on=\"say:Hello there\"",
        "select #c options=\"red,blue\" on=\"say:Colour {value}\"",
    ]))
    .unwrap();
    let h = |id: &str| doc.handler(doc.find(id).unwrap());
    assert_eq!(h("ask"), Some(Handler::Listen("name")));
    assert_eq!(h("read"), Some(Handler::Say("Hello there")));
    assert_eq!(h("c"), Some(Handler::Say("Colour {value}")));
}

#[test]
fn speech_action_errors() {
    bad(&["button #a \"A\" on=say:"], "bad-say");
    bad(&["button #a \"A\" on=listen:"], "bad-listen");
    bad(&["button #a \"A\" on=listen:Bad-Id"], "bad-listen");
    bad(&["button #a \"A\" on=listen:nope"], "listen-target");
    // The transcript lands in text a person can read and correct.
    bad(
        &["label #l \"x\"", "button #a \"A\" on=listen:l"],
        "listen-target",
    );
    bad(
        &[
            "input #p \"P\" kind=password",
            "button #a \"A\" on=listen:p",
        ],
        "listen-target",
    );
    // A button has no value; a password is never spoken.
    bad(&["button #a \"A\" on=say:{value}"], "say-value");
    bad(
        &["input #p \"P\" kind=password on=say:{value}"],
        "say-value",
    );
    // Not in a medical window: speech never rides along with alarms.
    bad(
        &["vital #hr src=hr", "button #a \"A\" on=say:hello"],
        "speech-medical",
    );
    assert_eq!(
        code("window\n  input #n \"N\"\n  button #a \"A\" on=listen:x\n"),
        (3, "listen-target")
    );
}

mod speech_action {
    use super::ui_runtime::{Action, App, Input};
    use super::*;

    fn app(src: &str) -> App {
        let doc = parse(src).expect("parses");
        let lay = layout(
            &doc,
            1280,
            720,
            Metrics {
                char_w: 8,
                char_h: 16,
            },
        );
        App::new(doc, lay)
    }

    fn press(a: &mut App, id: &str) -> Vec<Action> {
        let idx = a.doc().find(id).expect("id");
        let r = a.layout().rects[idx];
        a.feed(Input::Press {
            x: r.x + r.w / 2,
            y: r.y + r.h / 2,
        })
    }

    #[test]
    fn say_resolves_value_and_listen_names_target() {
        let mut a = app("window\n  select #c options=\"red,blue\" on=\"say:Colour {value}\"\n  input #n \"N\"\n  button #ask \"Ask\" on=listen:n\n");
        assert_eq!(
            press(&mut a, "c"),
            vec![Action::Say(String::from("Colour blue"))]
        );
        assert_eq!(
            press(&mut a, "ask"),
            vec![Action::Listen(String::from("n"))]
        );
        // The engine hands the transcript back through `set`, like `set:`.
        assert!(a.set("n", "Ada Lovelace").is_ok());
        assert_eq!(a.get("n").as_deref(), Some("Ada Lovelace"));
    }
}

// ── 2026-12-09: AI layer attributes on `video` ─────────────────────────────

#[test]
fn video_ai_helpers() {
    use ui_markup::{ai_class_entry, ai_label_fields, ai_layers, parse_unit_x100, AiLayers};
    assert_eq!(ai_layers("on"), Some(AiLayers::default()));
    assert_eq!(
        ai_layers("txt,det"),
        Some(AiLayers {
            det: true,
            seg: false,
            txt: true
        })
    );
    assert_eq!(ai_layers("det,det"), None);
    assert_eq!(ai_layers(""), None);
    assert_eq!(parse_unit_x100("0.4"), Some(40));
    assert_eq!(parse_unit_x100("0.05"), Some(5));
    assert_eq!(parse_unit_x100("1"), Some(100));
    for bad in ["1.5", ".4", "0.", "0.123", "2", "-0"] {
        assert_eq!(parse_unit_x100(bad), None, "{bad}");
    }
    assert_eq!(
        ai_class_entry("polyp:#f80:0.5"),
        Some(("polyp", 0xFF8800, 50))
    );
    assert_eq!(ai_class_entry("tool:#00ccff"), Some(("tool", 0x00CCFF, 0)));
    assert_eq!(ai_class_entry("Tool:#0cf"), None);
    assert_eq!(ai_label_fields("age,class"), Some(0b101));
    assert_eq!(ai_label_fields("age,age"), None);
}

// ── 2026-12-10: `video src=live` (one live pane per window) ────────────────

#[test]
fn video_src_live() {
    let ok = parse("window \"W\"\n  video #p src=live ai=\"det,seg\"\n").unwrap();
    assert_eq!(ok.nodes[1].attr("src"), Some("live"));
    // One live pane per window; a detect pane next to it is fine.
    let e = parse("window \"W\"\n  video #a src=live\n  video #b src=live\n")
        .err()
        .unwrap();
    assert_eq!((e.line, e.code), (3, "live-twice"));
    assert!(parse("window \"W\"\n  video #a src=live\n  video #b src=detect\n").is_ok());
}

// ── view3d shading definition (2026-12-13) ─────────────────────────────────

mod view3d_shade_tests {
    use super::view3d_shade::{
        pack, selfcheck_block, shade_record, unpack, Atlas, Record, SELFCHECK_SHA256,
        SELFCHECK_SIDE,
    };
    use sha2::{Digest, Sha256};

    fn rec(texel: u32, light: u32, gloss_add: u32, fx: u32, fy: u32) -> [u32; 2] {
        pack(Record {
            texel,
            light,
            gloss_add,
            fx,
            fy,
            level: 0,
            drawn: true,
        })
    }

    #[test]
    fn record_round_trips() {
        let lo = Record {
            texel: 0,
            light: 0,
            gloss_add: 0,
            fx: 0,
            fy: 0,
            level: 0,
            drawn: false,
        };
        let hi = Record {
            texel: u32::MAX,
            light: 1024,
            gloss_add: 255,
            fx: 15,
            fy: 15,
            level: 7,
            drawn: true,
        };
        assert_eq!(unpack(pack(lo)), lo);
        assert_eq!(unpack(pack(hi)), hi);
        assert_eq!(unpack(pack(Record { light: 2000, ..hi })).light, 1024);
    }

    #[test]
    fn not_drawn_is_zero() {
        let a = Atlas::from_level0(2, 2, vec![0xFFFFFF; 4]).unwrap();
        let mut r = unpack(rec(0, 1024, 150, 3, 3));
        r.drawn = false;
        assert_eq!(shade_record(&a.texels, a.w, pack(r)), 0);
    }

    #[test]
    fn flat_atlas_gives_lit_colour() {
        let a = Atlas::from_level0(2, 2, vec![0x00C0_8040; 4]).unwrap();
        assert_eq!(
            shade_record(&a.texels, 2, rec(0, 1024, 0, 0, 0)),
            0xFFC0_8040
        );
        assert_eq!(
            shade_record(&a.texels, 2, rec(0, 512, 0, 0, 0)),
            0xFF60_4020
        );
        // Any weights on one colour give that colour.
        assert_eq!(
            shade_record(&a.texels, 2, rec(0, 1024, 0, 9, 13)),
            0xFFC0_8040
        );
        let white = Atlas::from_level0(2, 2, vec![0xFF_FFFF; 4]).unwrap();
        assert_eq!(
            shade_record(&white.texels, 2, rec(0, 1024, 150, 0, 0)),
            0xFFFC_FCFC
        );
    }

    #[test]
    fn bilinear_midpoint() {
        let a = Atlas::from_level0(2, 2, vec![0, 0xFF_0000, 0, 0xFF_0000]).unwrap();
        assert_eq!(
            shade_record(&a.texels, 2, rec(0, 1024, 0, 8, 0)),
            0xFF7C_0000
        );
        // The wrap column: right of the last texel is column 0 again.
        assert_eq!(
            shade_record(&a.texels, 2, rec(1, 1024, 0, 15, 0)),
            0xFF0C_0000
        );
        // The clamp row: below the last row is the last row.
        let v = Atlas::from_level0(2, 2, vec![0, 0, 0xFF, 0xFF]).unwrap();
        let last_row = v.texel_index(0, 0, 1);
        assert_eq!(
            shade_record(&v.texels, 2, rec(last_row, 1024, 0, 0, 15)),
            0xFF00_00FC
        );
    }

    #[test]
    fn levels_halve_and_average() {
        let checker: Vec<u32> = (0..16)
            .map(|i| {
                if (i % 4 + i / 4) % 2 == 0 {
                    0
                } else {
                    0xFF_FFFF
                }
            })
            .collect();
        let a = Atlas::from_level0(4, 4, checker).unwrap();
        assert_eq!(a.levels, 3);
        assert_eq!(a.level_base(1), 25); // 5x5 with the padding
        assert_eq!(a.level_size(1), (2, 2));
        assert_eq!(a.level_base(2), 25 + 9);
        assert_eq!(a.texels.len(), 25 + 9 + 4);
        for i in 25..25 + 9 {
            assert_eq!(a.texels[i], 0x7F_7F7F);
        }
    }

    #[test]
    fn from_level0_rejects() {
        assert!(Atlas::from_level0(3, 4, vec![0; 12]).is_none());
        assert!(Atlas::from_level0(4, 4, vec![0; 15]).is_none());
        assert!(Atlas::from_level0(0, 4, vec![]).is_none());
        assert!(Atlas::from_level0(8192, 1, vec![0; 8192]).is_none());
    }

    #[test]
    fn out_of_range_texel_never_panics() {
        let a = Atlas::from_level0(2, 2, vec![0xFF_FFFF; 4]).unwrap();
        let far = pack(Record {
            level: 7,
            ..unpack(rec(u32::MAX, 1024, 0, 15, 15))
        });
        assert_eq!(shade_record(&a.texels, 2, far) >> 24, 0xFF);
        assert_eq!(shade_record(&[], 0, far) >> 24, 0xFF);
    }

    /// The glue's frame buffers are bounded: a box over 1920x1080 pixels
    /// is not drawn by the textured path (review 2026-12-13: `prepare`
    /// takes sides up to 4096, which would have been 200 MB of buffers).
    #[test]
    fn frame_buffers_are_capped_at_full_hd() {
        use super::view3d_shade::{box_fits, MAX_FRAME_PIXELS};
        assert_eq!(MAX_FRAME_PIXELS, 1920 * 1080);
        assert!(box_fits(1920, 1080) && box_fits(1080, 1920) && box_fits(1, 1));
        assert!(box_fits(1244, 396));
        assert!(!box_fits(1921, 1080) && !box_fits(4096, 4096));
        assert!(!box_fits(0, 10) && !box_fits(10, 0));
        assert!(!box_fits(usize::MAX, usize::MAX) && !box_fits(usize::MAX, 2));
    }

    /// `vga::write_rows` clips with this: whole rows of `w` pixels at
    /// (x, y) in a mode, never past its right or bottom edge.
    #[test]
    fn clip_rows_keeps_writes_inside_the_mode() {
        use super::view3d_shade::clip_rows;
        // Inside: all columns, all rows.
        assert_eq!(clip_rows(10, 20, 100, 100 * 50, 800, 600), Some((100, 50)));
        // Past the right edge: fewer columns, rows unchanged.
        assert_eq!(clip_rows(750, 0, 100, 100 * 50, 800, 600), Some((50, 50)));
        // Past the bottom: fewer rows.
        assert_eq!(clip_rows(0, 580, 100, 100 * 50, 800, 600), Some((100, 20)));
        // Origin outside the mode, no width, no whole row, no mode.
        assert_eq!(clip_rows(800, 0, 100, 5000, 800, 600), None);
        assert_eq!(clip_rows(0, 600, 100, 5000, 800, 600), None);
        assert_eq!(clip_rows(0, 0, 0, 5000, 800, 600), None);
        assert_eq!(clip_rows(0, 0, 100, 99, 800, 600), None);
        assert_eq!(clip_rows(0, 0, 100, 5000, 0, 0), None);
        // A length that is not a multiple of the width: rounded down.
        assert_eq!(clip_rows(0, 0, 100, 100 * 3 + 40, 800, 600), Some((100, 3)));
        // Huge numbers never overflow.
        assert_eq!(
            clip_rows(usize::MAX, usize::MAX, usize::MAX, usize::MAX, 800, 600),
            None
        );
    }

    #[test]
    fn selfcheck_block_is_pinned() {
        let (atlas, w, records) = selfcheck_block();
        assert_eq!(records.len(), SELFCHECK_SIDE * SELFCHECK_SIDE);
        let un: Vec<Record> = records.iter().map(|r| unpack(*r)).collect();
        assert!(un.iter().any(|r| !r.drawn));
        assert!(un.iter().any(|r| r.fx == 15) && un.iter().any(|r| r.fy == 15));
        assert!(un.iter().any(|r| r.light == 0) && un.iter().any(|r| r.light == 1024));
        assert!(un.iter().any(|r| r.gloss_add == 150));
        assert!(un.iter().any(|r| r.level == 0) && un.iter().any(|r| r.level == 4));
        // Every record's four texels exist.
        for r in &un {
            let stride = (w >> r.level) + 1;
            assert!(((r.texel + stride + 1) as usize) < atlas.len());
        }
        let mut h = Sha256::new();
        for r in &records {
            h.update(shade_record(&atlas, w, *r).to_le_bytes());
        }
        let got: [u8; 32] = h.finalize().into();
        assert_eq!(got, SELFCHECK_SHA256, "new hash: {got:?}");
    }
}

// ── view3d shade shader text vs the colour definition (2026-12-13) ─────────
//
// The Mali shade kernel is hand-assembled and cannot run on the host.  This
// interpreter runs the .vasm TEXT with the meaning this project relies on for
// the few ops the board-proven blit kernel uses, one thread per pixel, and
// holds it to `shade_record`.  It also refuses any other op, any read of a
// register nobody wrote, and any memory access outside the four ranges - so
// a guard that is missing shows up here and not as a GPU page fault.  It does
// NOT prove the silicon agrees: the boot self-check on the board does.

mod view3d_shade_vasm {
    use super::view3d_shade::{
        pack, patch_view3d_shade_params, selfcheck_block, shade_record, Record, View3dShadeParams,
        SELFCHECK_H, SELFCHECK_SIDE, SELFCHECK_W, SHADE_PARAM_SENTINELS, SHADE_SPD_WORD0,
    };

    const VASM: &str = include_str!("../assets/mali/shaders/view3d_shade_cs.vasm");
    const BLOB: &[u8] = include_bytes!("../assets/mali/shaders/view3d_shade_cs.valhallblob");

    const REC: u32 = 0x1000_0000;
    const ATLAS: u32 = 0x2000_0000;
    const DST: u32 = 0x3000_0000;
    const SCRATCH: u32 = 0x4000_0000;
    const UNTOUCHED: u32 = 0x1111_1111;

    struct Mem {
        ranges: Vec<(u32, Vec<u32>)>,
    }

    impl Mem {
        fn word(&mut self, addr: u32, hi: u32) -> &mut u32 {
            assert_eq!(hi, 0, "address above 4 GiB: {hi:#x}:{addr:#x}");
            assert_eq!(addr % 4, 0, "unaligned access {addr:#x}");
            for (base, words) in &mut self.ranges {
                if addr >= *base && ((addr - *base) / 4) < words.len() as u32 {
                    return &mut words[((addr - *base) / 4) as usize];
                }
            }
            panic!("access outside every mapped range: {addr:#x}");
        }
    }

    fn reg(s: &str) -> usize {
        let s = s.trim().trim_start_matches('@');
        let s = s.split('.').next().unwrap();
        let n: usize = s.strip_prefix('r').expect("register").parse().unwrap();
        assert!(n < 48 || n == 58 || n == 60, "register r{n} is not allowed");
        n
    }

    fn imm(s: &str, p: &View3dShadeParams) -> u32 {
        let s = s.trim().trim_start_matches('#');
        let v = u32::from_str_radix(s.strip_prefix("0x").expect("hex immediate"), 16).unwrap();
        let vals = [
            p.rec_base,
            p.atlas_base,
            p.atlas_w,
            p.dst_base,
            p.dst_row_pixels,
            p.w,
            p.h,
            p.scratch,
            p.atlas_texels,
        ];
        match SHADE_PARAM_SENTINELS.iter().position(|&x| x == v) {
            Some(i) => vals[i],
            None => v,
        }
    }

    /// One thread.  Returns nothing: the effect is in `mem`.
    fn run_thread(p: &View3dShadeParams, mem: &mut Mem, col: u32, row: u32) {
        let mut r: [Option<u32>; 64] = [None; 64];
        r[60] = Some(col);
        r[58] = Some(row);
        let get = |r: &[Option<u32>; 64], s: &str| {
            let n = reg(s);
            r[n].unwrap_or_else(|| panic!("r{n} read before it was written"))
        };
        let mut loads_pending = false;
        let mut ended = false;
        for line in VASM.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            assert!(!ended, "instruction after .end: {line}");
            let (mn, rest) = line.split_once(' ').expect("operands");
            let ops: Vec<&str> = rest.split(',').map(str::trim).collect();
            let wait = mn.contains(".wait1");
            let end = mn.ends_with(".end");
            let base = mn.replace(".wait1", "");
            let base = base.strip_suffix(".end").unwrap_or(&base);
            let is_load = base == "LOAD.i32.unsigned.slot1";
            if loads_pending && !is_load {
                assert!(wait, "result of a load used without .wait1: {line}");
                loads_pending = false;
            }
            match base {
                "MOV.i32" => r[reg(ops[0])] = Some(imm(ops[1], p)),
                "IADD_IMM.i32" => {
                    r[reg(ops[0])] = Some(get(&r, ops[1]).wrapping_add(imm(ops[2], p)));
                }
                "IADD.u32" => {
                    r[reg(ops[0])] = Some(get(&r, ops[1]).wrapping_add(get(&r, ops[2])));
                }
                "IMUL.i32" => {
                    r[reg(ops[0])] = Some(get(&r, ops[1]).wrapping_mul(get(&r, ops[2])));
                }
                "RSHIFT_OR.i32" => {
                    assert!(ops[2].ends_with(".b00"), "shift operand: {line}");
                    let sh = get(&r, ops[2]) & 0xFF;
                    assert!(sh < 32, "shift by {sh}: {line}");
                    r[reg(ops[0])] = Some((get(&r, ops[1]) >> sh) | get(&r, ops[3]));
                }
                "CSEL.u32.lt" => {
                    let v = if get(&r, ops[1]) < get(&r, ops[2]) {
                        get(&r, ops[3])
                    } else {
                        get(&r, ops[4])
                    };
                    r[reg(ops[0])] = Some(v);
                }
                "LOAD.i32.unsigned.slot1" => {
                    assert_eq!(ops[2], "offset:0");
                    let a = reg(ops[1]);
                    let (lo, hi) = (r[a].expect("address"), r[a + 1].expect("address hi"));
                    r[reg(ops[0])] = Some(*mem.word(lo, hi));
                    loads_pending = true;
                }
                "STORE.i32.slot0" => {
                    assert_eq!(ops[2], "offset:0");
                    let a = reg(ops[1]);
                    let (lo, hi) = (r[a].expect("address"), r[a + 1].expect("address hi"));
                    *mem.word(lo, hi) = get(&r, ops[0]);
                }
                other => panic!("op outside the board-proven set: {other}"),
            }
            ended = end;
        }
        assert!(ended, "no .end");
    }

    /// Shade a `w` x `h` box at (`x`, `y`) of a `sw` x `sh` surface the way
    /// the dispatch does: every row, columns in groups of eight.
    fn run(
        atlas: &[u32],
        atlas_w: u32,
        records: &[[u32; 2]],
        (w, h): (u32, u32),
        (x, y, sw, sh): (u32, u32, u32, u32),
    ) -> Vec<u32> {
        assert_eq!(records.len(), (w * h) as usize);
        let p = View3dShadeParams {
            rec_base: REC,
            atlas_base: ATLAS,
            atlas_w,
            dst_base: DST + (y * sw + x) * 4,
            dst_row_pixels: sw,
            w,
            h,
            scratch: SCRATCH,
            atlas_texels: atlas.len() as u32,
        };
        let mut mem = Mem {
            ranges: vec![
                (REC, records.iter().flat_map(|r| [r[0], r[1]]).collect()),
                (ATLAS, atlas.to_vec()),
                (DST, vec![UNTOUCHED; (sw * sh) as usize]),
                (SCRATCH, vec![0; 16]),
            ],
        };
        for row in 0..h {
            for col in 0..w.div_ceil(8) * 8 {
                run_thread(&p, &mut mem, col, row);
            }
        }
        assert_eq!(mem.ranges[0].1.len(), records.len() * 2);
        assert_eq!(mem.ranges[1].1, atlas, "the atlas was written");
        mem.ranges.swap_remove(2).1
    }

    fn check(
        atlas: &[u32],
        atlas_w: u32,
        records: &[[u32; 2]],
        (w, h): (u32, u32),
        (x, y, sw, sh): (u32, u32, u32, u32),
    ) {
        let dst = run(atlas, atlas_w, records, (w, h), (x, y, sw, sh));
        for py in 0..sh {
            for px in 0..sw {
                let got = dst[(py * sw + px) as usize];
                let inside = px >= x && px < x + w && py >= y && py < y + h;
                let want = if inside {
                    let c = shade_record(atlas, atlas_w, records[((py - y) * w + px - x) as usize]);
                    if c == 0 {
                        UNTOUCHED
                    } else {
                        c
                    }
                } else {
                    UNTOUCHED
                };
                assert_eq!(got, want, "pixel ({px}, {py})");
            }
        }
    }

    #[test]
    fn selfcheck_block_matches_shade_record() {
        let (atlas, aw, records) = selfcheck_block();
        let s = SELFCHECK_SIDE as u32;
        check(&atlas, aw, &records, (s, s), (7, 3, 100, 80));
    }

    /// The box the BOARD shades before arming (review 2026-12-13): its width
    /// is no multiple of the workgroup width, so the guarded-off columns run
    /// on silicon before any real frame does.
    #[test]
    fn the_board_self_check_box_has_guarded_off_columns() {
        assert_ne!(SELFCHECK_W % 8, 0);
        assert!(SELFCHECK_W <= SELFCHECK_SIDE && SELFCHECK_H <= SELFCHECK_SIDE);
        let (atlas, aw, records) = selfcheck_block();
        let (w, h) = (SELFCHECK_W as u32, SELFCHECK_H as u32);
        let rec = &records[..SELFCHECK_W * SELFCHECK_H];
        // The box's records still cover what the full block was built for.
        assert!(rec.iter().any(|r| r[1] & 1 == 0) && rec.iter().any(|r| (r[1] >> 1) & 7 == 4));
        check(&atlas, aw, rec, (w, h), (0, 0, w, h + 1));
    }

    /// The register file the shade program declares must hold every
    /// register the text names (review 2026-12-13: it declared 32 per
    /// thread = r0-r15 and r48-r63 while the text uses up to r47).
    #[test]
    fn the_declared_register_file_holds_every_register_used() {
        let mut top = 0;
        for line in VASM.lines().filter(|l| !l.trim_start().starts_with('#')) {
            for tok in line.split(|c: char| !c.is_ascii_alphanumeric()) {
                if let Some(n) = tok.strip_prefix('r').and_then(|n| n.parse::<u32>().ok()) {
                    if n < 48 {
                        top = top.max(n);
                    }
                }
            }
        }
        assert!(top > 15, "the text uses r{top}");
        // Bits 30..31: 0 = 64 registers per thread, 2 = 32 per thread.
        assert_eq!(
            SHADE_SPD_WORD0 >> 30,
            0,
            "r{top} needs the 64-register file"
        );
        assert_eq!(
            SHADE_SPD_WORD0 & 0x3FFF_FFFF,
            8 | (1 << 4),
            "the blit's other bits"
        );
    }

    #[test]
    fn a_width_that_is_no_multiple_of_eight_stays_in_the_box() {
        let (atlas, aw, records) = selfcheck_block();
        check(&atlas, aw, &records[..61 * 10], (61, 10), (0, 0, 61, 10));
        check(&atlas, aw, &records[..3], (3, 1), (2, 1, 9, 3));
    }

    #[test]
    fn light_above_full_is_held_to_full() {
        let (atlas, aw, _) = selfcheck_block();
        let mut r = pack(Record {
            texel: 20,
            light: 1024,
            gloss_add: 7,
            fx: 5,
            fy: 9,
            level: 0,
            drawn: true,
        });
        r[1] |= 0x7FF << 20;
        let records = vec![r; 8];
        check(&atlas, aw, &records, (8, 1), (0, 0, 8, 1));
    }

    #[test]
    fn a_texel_outside_the_atlas_touches_nothing() {
        let (atlas, aw, _) = selfcheck_block();
        let len = atlas.len() as u32;
        let stride = aw + 1;
        let mk = |texel| {
            pack(Record {
                texel,
                light: 1024,
                gloss_add: 0,
                fx: 3,
                fy: 3,
                level: 0,
                drawn: true,
            })
        };
        // The last index whose four texels exist, then the first that does
        // not, the atlas end, and indices that wrap a 32-bit address.
        let records = vec![
            mk(len - stride - 2),
            mk(len - stride - 1),
            mk(len - 1),
            mk(len),
            mk(0x4000_0000),
            mk(u32::MAX),
            mk(u32::MAX - stride),
            mk(0),
        ];
        let dst = run(&atlas, aw, &records, (8, 1), (0, 0, 8, 1));
        assert_eq!(dst[0], shade_record(&atlas, aw, records[0]));
        assert_eq!(&dst[1..7], &[UNTOUCHED; 6]);
        assert_eq!(dst[7], shade_record(&atlas, aw, records[7]));
    }

    #[test]
    fn view3d_shade_patch() {
        // The committed blob is this text, eight bytes an instruction.
        let n = VASM
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
            .count();
        assert_eq!(BLOB.len(), n * 8, "re-assemble the blob from the .vasm");
        for s in SHADE_PARAM_SENTINELS {
            let hits = BLOB.windows(4).filter(|w| *w == s.to_le_bytes()).count();
            assert_eq!(hits, 1, "sentinel {s:#x}");
            assert!(
                VASM.contains(&format!("#0x{s:08X}")),
                "sentinel {s:#x} in the text"
            );
        }
        let p = View3dShadeParams {
            rec_base: 0x0101_0101,
            atlas_base: 0x0202_0202,
            atlas_w: 0x0303_0303,
            dst_base: 0x0404_0404,
            dst_row_pixels: 0x0505_0505,
            w: 0x0606_0606,
            h: 0x0707_0707,
            scratch: 0x0808_0808,
            atlas_texels: 0x0909_0909,
        };
        let mut blob = BLOB.to_vec();
        assert!(patch_view3d_shade_params(&mut blob, &p));
        for (i, s) in SHADE_PARAM_SENTINELS.iter().enumerate() {
            let v = 0x0101_0101u32 * (i as u32 + 1);
            assert_eq!(blob.windows(4).filter(|w| *w == v.to_le_bytes()).count(), 1);
            assert!(!blob.windows(4).any(|w| w == s.to_le_bytes()));
        }
        assert_eq!(blob.len(), BLOB.len());
        // A second patch finds no sentinel; neither does a blob without them.
        assert!(!patch_view3d_shade_params(&mut blob, &p));
        let mut zero = vec![0u8; BLOB.len()];
        assert!(!patch_view3d_shade_params(&mut zero, &p));
        assert!(zero.iter().all(|&b| b == 0));
        // One sentinel twice is refused and nothing is written.
        let mut twice = BLOB.to_vec();
        twice.extend_from_slice(&SHADE_PARAM_SENTINELS[3].to_le_bytes());
        let before = twice.clone();
        assert!(!patch_view3d_shade_params(&mut twice, &p));
        assert_eq!(twice, before);
    }
}

// ── view3d shade: where the GPU may write (2026-12-13) ─────────────────────

mod view3d_shade_dst_tests {
    use super::view3d_shade::{range_is_32bit, tail_dst, view3d_dst};

    const VA: u64 = 0x1000_0000;

    #[test]
    fn a_box_inside_the_surface_gets_its_first_pixel() {
        assert_eq!(
            view3d_dst(1920, 1080, VA, 0, 0, 1, 1),
            Some((0x1000_0000, 1920))
        );
        assert_eq!(
            view3d_dst(1920, 1080, VA, 10, 2, 480, 396),
            Some((0x1000_0000 + (2 * 1920 + 10) * 4, 1920))
        );
    }

    #[test]
    fn a_box_may_touch_the_edges_and_no_more() {
        assert!(view3d_dst(1920, 1080, VA, 0, 0, 1920, 1080).is_some());
        assert!(view3d_dst(1920, 1080, VA, 1440, 684, 480, 396).is_some());
        assert_eq!(view3d_dst(1920, 1080, VA, 1441, 684, 480, 396), None);
        assert_eq!(view3d_dst(1920, 1080, VA, 1440, 685, 480, 396), None);
        assert_eq!(view3d_dst(1920, 1080, VA, 1920, 0, 1, 1), None);
        assert_eq!(view3d_dst(1920, 1080, VA, 0, 1080, 1, 1), None);
        assert_eq!(view3d_dst(1920, 1080, VA, u32::MAX, 0, 2, 1), None);
        assert_eq!(view3d_dst(1920, 1080, VA, 0, u32::MAX, 1, 2), None);
    }

    #[test]
    fn an_empty_box_or_surface_is_refused() {
        assert_eq!(view3d_dst(1920, 1080, VA, 0, 0, 0, 5), None);
        assert_eq!(view3d_dst(1920, 1080, VA, 0, 0, 5, 0), None);
        assert_eq!(view3d_dst(0, 1080, VA, 0, 0, 1, 1), None);
        assert_eq!(view3d_dst(1920, 0, VA, 0, 0, 1, 1), None);
    }

    #[test]
    fn a_box_over_the_frame_cap_is_refused() {
        // 3840x2160 surface: the box cap is 1920x1080 pixels.
        assert!(view3d_dst(3840, 2160, VA, 0, 0, 1920, 1080).is_some());
        assert_eq!(view3d_dst(3840, 2160, VA, 0, 0, 1921, 1080), None);
        assert!(view3d_dst(3840, 2160, VA, 0, 0, 3840, 540).is_some());
        assert_eq!(view3d_dst(3840, 2160, VA, 0, 0, 3840, 541), None);
    }

    #[test]
    fn a_surface_that_leaves_32_bits_is_refused() {
        let bytes = 1920u64 * 1080 * 4;
        let last_ok = (1u64 << 32) - bytes;
        assert!(view3d_dst(1920, 1080, last_ok, 0, 0, 8, 8).is_some());
        assert_eq!(view3d_dst(1920, 1080, last_ok + 4, 0, 0, 8, 8), None);
        assert_eq!(view3d_dst(1920, 1080, 1 << 32, 0, 0, 8, 8), None);
        assert_eq!(view3d_dst(1920, 1080, u64::MAX, 0, 0, 8, 8), None);
        assert_eq!(view3d_dst(u32::MAX, u32::MAX, 0, 0, 0, 8, 8), None);
    }

    #[test]
    fn ranges_are_held_to_32_bits() {
        assert!(range_is_32bit(0, 1 << 32));
        assert!(range_is_32bit(0xFFFF_F000, 0x1000));
        assert!(!range_is_32bit(0xFFFF_F000, 0x1001));
        assert!(!range_is_32bit(1 << 32, 1));
        assert!(!range_is_32bit(u64::MAX, 2));
        assert!(!range_is_32bit(0, 0));
    }

    #[test]
    fn the_self_check_destination_follows_its_records() {
        // n records of 8 bytes, then n pixels of 4 bytes, inside the range.
        assert_eq!(tail_dst(VA, 6144, 4096), Some(0x1000_0000 + 4096 * 8));
        assert_eq!(tail_dst(VA, 6143, 4096), None);
        assert_eq!(tail_dst(VA, 6144, 0), None);
        assert_eq!(tail_dst((1 << 32) - 6144 * 8, 6144, 4096).is_some(), true);
        assert_eq!(tail_dst((1 << 32) - 6144 * 8 + 8, 6144, 4096), None);
        assert_eq!(tail_dst(VA, usize::MAX, usize::MAX), None);
    }
}

// ── view3d shade: when the GPU may be used (2026-12-13) ────────────────────

mod view3d_gpu_gate_tests {
    use super::view3d_shade::{GpuGate, GpuState};

    fn on() -> GpuGate {
        let mut g = GpuGate::new();
        g.set(true);
        g
    }

    #[test]
    fn a_new_gate_is_off_until_the_operator_switches_it_on() {
        // Review 2026-12-13: the shader has never run on a Mali, so a boot
        // must not try it unasked.
        let mut g = GpuGate::new();
        assert_eq!(g.state(), GpuState::Off);
        assert!(!g.wants_check() && !g.armed());
        assert_eq!(g.word(), "off");
        assert!(!g.checked(Ok(())), "a result while off changes nothing");
        assert_eq!(g.state(), GpuState::Off);
        g.set(true);
        assert_eq!(g.state(), GpuState::Unchecked);
        assert!(g.wants_check() && !g.armed());
        assert_eq!(g.word(), "unchecked");
    }

    #[test]
    fn a_passed_check_arms() {
        let mut g = on();
        assert!(g.checked(Ok(())));
        assert!(g.armed() && !g.wants_check());
        assert_eq!(g.word(), "on");
    }

    #[test]
    fn a_failed_check_latches_with_its_reason_and_reports_once() {
        for why in ["mismatch", "submit", "spill"] {
            let mut g = on();
            assert!(g.checked(Err(why)), "the first failure is reported");
            assert_eq!(g.state(), GpuState::Failed(why));
            assert!(!g.armed() && !g.wants_check());
            assert_eq!(g.word(), why);
        }
    }

    #[test]
    fn a_check_that_could_not_run_is_asked_again() {
        let mut g = on();
        assert!(g.checked(Err("no-context")));
        assert_eq!(g.state(), GpuState::Unchecked);
        assert!(g.wants_check());
        assert_eq!(g.word(), "waiting (no-context)");
        assert!(
            !g.checked(Err("no-context")),
            "the same reason is not reported twice"
        );
        assert!(g.checked(Err("no-buffers")));
        assert_eq!(g.word(), "waiting (no-buffers)");
        assert!(g.checked(Ok(())));
        assert!(g.armed());
    }

    #[test]
    fn only_a_failed_submit_latches_an_armed_gate() {
        let mut g = on();
        g.checked(Ok(()));
        // `none` is what a stale reason word looks like after a good frame
        // (review 2026-12-13: a box past the bottom edge latched on it).
        for why in [
            "box",
            "surface",
            "no-context",
            "no-buffers",
            "none",
            "anything",
        ] {
            assert!(!g.frame_refused(why));
            assert!(g.armed(), "{why} is not a GPU failure");
        }
        assert!(g.frame_refused("submit"), "reported");
        assert_eq!(g.state(), GpuState::Failed("submit"));
        assert!(!g.frame_refused("submit"), "already latched");
        // "latched" is glaccel's own word for a failure it already booked.
        let mut g = on();
        g.checked(Ok(()));
        assert!(g.frame_refused("latched"));
        assert_eq!(g.state(), GpuState::Failed("submit"));
    }

    #[test]
    fn the_operator_switch() {
        let mut g = on();
        g.checked(Ok(()));
        g.set(false);
        assert_eq!(g.state(), GpuState::Off);
        assert_eq!(g.word(), "off");
        g.set(true);
        g.checked(Err("mismatch"));
        g.set(true);
        assert!(g.wants_check(), "on clears a latched failure");
        // On while armed checks again too: the operator asked for the check.
        g.checked(Ok(()));
        g.set(true);
        assert!(g.wants_check() && !g.armed());
    }
}

// ── view3d baked textures (2026-12-13) ─────────────────────────────────────

mod view3d_atlas_tests {
    use super::ui_view3d::{
        builtin, lining_rgb, render, sample_point, textured, tissue_rgb, unbaked, Textured, View,
    };
    use std::sync::OnceLock;

    /// Baking is the slow part: once per test binary.
    pub fn colon() -> &'static Textured {
        static C: OnceLock<Textured> = OnceLock::new();
        C.get_or_init(|| {
            let t0 = std::time::Instant::now();
            let t = textured("colon").unwrap();
            if std::env::var("NXUI_VIEW3D_TIMING").is_ok() {
                eprintln!("view3d bake colon: {:?}", t0.elapsed());
            }
            t
        })
    }
    pub fn bladder() -> &'static Textured {
        static B: OnceLock<Textured> = OnceLock::new();
        B.get_or_init(|| {
            let t0 = std::time::Instant::now();
            let t = textured("bladder").unwrap();
            if std::env::var("NXUI_VIEW3D_TIMING").is_ok() {
                eprintln!("view3d bake bladder: {:?}", t0.elapsed());
            }
            t
        })
    }

    #[test]
    fn textured_only_for_colon_and_bladder() {
        for name in [
            "cube", "pyramid", "sphere", "cylinder", "cone", "torus", "", "x",
        ] {
            assert!(textured(name).is_none(), "{name}");
        }
        assert_eq!((colon().atlas.w, colon().atlas.h), (1024, 1024));
        assert_eq!((bladder().atlas.w, bladder().atlas.h), (1024, 1024));
        for t in [colon(), bladder()] {
            assert_eq!(t.uv.len(), t.mesh.verts.len());
            assert!(t.mesh.verts.len() <= super::ui_view3d::MAX_VERTS);
            assert!(t.mesh.tris.len() <= super::ui_view3d::MAX_TRIS);
        }
    }

    #[test]
    fn atlas_is_deterministic() {
        assert_eq!(textured("bladder").unwrap().atlas, bladder().atlas);
    }

    #[test]
    fn every_texel_is_filled() {
        for (name, t) in [("colon", colon()), ("bladder", bladder())] {
            let stride = (t.atlas.w + 1) as usize;
            for y in 0..=t.atlas.h as usize {
                for x in 0..stride {
                    assert_ne!(t.atlas.texels[y * stride + x], 0, "{name} texel {x},{y}");
                }
            }
        }
    }

    #[test]
    fn seam_and_cap_have_no_wide_triangle() {
        for (name, t) in [("colon", colon()), ("bladder", bladder())] {
            for tri in &t.mesh.tris {
                let u: Vec<i32> = tri.iter().map(|i| t.uv[*i as usize][0]).collect();
                let range = u.iter().max().unwrap() - u.iter().min().unwrap();
                assert!(range < 65536 / 4, "{name} {tri:?} spans {range}");
                for i in tri {
                    let [u, v] = t.uv[*i as usize];
                    assert!((0..=65536).contains(&u) && (0..=65536).contains(&v));
                }
            }
        }
    }

    /// A texel is the mean of the solid texture at its 2x2 bake samples.
    #[test]
    fn texel_matches_the_solid_texture() {
        for (t, lining) in [(colon(), true), (bladder(), false)] {
            let stride = t.atlas.w + 1;
            for k in 0..50u32 {
                let (x, y) = ((k * 131 + 7) % t.atlas.w, (k * 977 + 3) % t.atlas.h);
                let mut sum = [0u32; 3];
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let p = sample_point(t, 2 * x + dx, 2 * y + dy).expect("covered");
                    let c = if lining { lining_rgb(p) } else { tissue_rgb(p) };
                    for (s, shift) in sum.iter_mut().zip([16, 8, 0]) {
                        *s += (c >> shift) & 0xFF;
                    }
                }
                let want = ((sum[0] / 4) << 16) | ((sum[1] / 4) << 8) | (sum[2] / 4);
                let got = t.atlas.texels[(y * stride + x) as usize];
                assert_eq!(got & 0xFF_FFFF, want, "texel {x},{y}");
            }
        }
    }

    /// The texel under a vertex's own coordinates holds a point next to
    /// that vertex: texture and geometry agree.
    #[test]
    fn sample_point_is_near_its_vertex() {
        for t in [colon(), bladder()] {
            let (w2, h2) = (t.atlas.w as i64 * 2, t.atlas.h as i64 * 2);
            for (i, uv) in t.uv.iter().enumerate().step_by(37) {
                let x = ((uv[0] as i64 * w2) >> 16).min(w2 - 1);
                let y = ((uv[1] as i64 * h2) >> 16).min(h2 - 1);
                let p = sample_point(t, x as u32, y as u32).expect("covered");
                let v = t.mesh.verts[i];
                let d2: i64 = (0..3).map(|k| i64::from(p[k] - v[k]).pow(2)).sum();
                assert!(d2 < 60 * 60, "vertex {i} {v:?} vs sample point {p:?}");
            }
        }
    }

    /// Baking in row bands (the kernel does, on the worker pool) gives the
    /// serial atlas, and rows outside the atlas or short buffers are safe.
    #[test]
    fn banded_bake_equals_serial() {
        let u = unbaked("bladder").unwrap();
        let (w, h) = (u.w as usize, u.h as usize);
        let mut acc = vec![0u32; w * h];
        let mut seen = vec![0u8; w * h];
        for (y0, y1) in [(0u32, 5u32), (5, 300), (300, 1024)] {
            let (a, b) = (y0 as usize * w, y1 as usize * w);
            u.bake_rows(y0, y1, &mut acc[a..b], &mut seen[a..b]);
        }
        u.bake_rows(1600, 1700, &mut [], &mut []);
        u.bake_rows(9, 3, &mut [0; 4], &mut [0; 4]);
        u.bake_rows(0, 1024, &mut [0; 7], &mut [0; 7]);
        assert!(u.finish(&acc, &seen).unwrap().atlas == bladder().atlas);
        assert!(unbaked("torus").is_none());
    }

    #[test]
    fn same_silhouette_as_builtin() {
        let view = View {
            yaw: 30,
            pitch: 20,
            zoom: 100,
            wire: false,
        };
        let draw = |m: &super::ui_view3d::Mesh| {
            let mut px = vec![false; 360 * 360];
            render(m, view, 360, 360, 0xFF40_80FF, |y, x0, x1, _| {
                for x in x0..x1 {
                    px[(y * 360 + x) as usize] = true;
                }
            });
            px
        };
        assert!(draw(&bladder().mesh) == draw(&builtin("bladder").unwrap()));
        assert!(draw(&colon().mesh) == draw(&builtin("colon").unwrap()));
    }
}

// ── view3d visibility records + atlas shading (2026-12-13) ─────────────────

mod view3d_records_tests {
    use super::ui_view3d::{builtin, prepare, render, shade_rows, Surface, Textured, View};
    use super::view3d_atlas_tests::{bladder, colon};
    use super::view3d_shade::unpack;
    use sha2::{Digest, Sha256};

    const FRONT: View = View {
        yaw: 30,
        pitch: 20,
        zoom: 100,
        wire: false,
    };
    const AHEAD: View = View {
        yaw: 0,
        pitch: 0,
        zoom: 100,
        wire: false,
    };

    fn records(t: &Textured, view: View, w: i32, h: i32, s: Surface) -> Vec<[u32; 2]> {
        let p = prepare(t, view, w, h, s).expect("prepared");
        assert_eq!(p.size(), (w, h));
        let mut out = vec![[0u32; 2]; (w * h) as usize];
        p.records_rows(0, h, &mut out);
        out
    }

    fn picture(t: &Textured, view: View, w: i32, h: i32, s: Surface) -> Vec<u32> {
        let rec = records(t, view, w, h, s);
        let mut px = vec![0u32; rec.len()];
        shade_rows(&t.atlas, &rec, &mut px);
        px
    }

    #[test]
    fn colon_fills_the_box() {
        for (w, h) in [(360, 360), (640, 300), (300, 520)] {
            for yaw in (0..360).step_by(90) {
                for pitch in [-90, 0, 15] {
                    for zoom in [25, 100, 400] {
                        let v = View {
                            yaw,
                            pitch,
                            zoom,
                            wire: false,
                        };
                        let rec = records(colon(), v, w, h, Surface::Lining);
                        let gaps = rec.iter().filter(|r| !unpack(**r).drawn).count();
                        assert_eq!(gaps, 0, "{w}x{h} yaw {yaw} pitch {pitch} zoom {zoom}");
                    }
                }
            }
        }
    }

    #[test]
    fn every_record_names_texels_inside_the_atlas() {
        for (t, s, v) in [
            (colon(), Surface::Lining, AHEAD),
            (bladder(), Surface::Tissue, FRONT),
        ] {
            for r in records(t, v, 320, 240, s) {
                let r = unpack(r);
                if r.drawn {
                    assert!(r.level < t.atlas.levels);
                    let stride = (t.atlas.w >> r.level) + 1;
                    assert!(((r.texel + stride + 1) as usize) < t.atlas.texels.len());
                }
            }
        }
    }

    #[test]
    fn bladder_covers_the_flat_silhouette() {
        let (w, h) = (360, 360);
        let rec = records(bladder(), FRONT, w, h, Surface::Tissue);
        let mut flat = vec![false; (w * h) as usize];
        render(
            &builtin("bladder").unwrap(),
            FRONT,
            w,
            h,
            0xFF40_80FF,
            |y, x0, x1, _| {
                for x in x0..x1 {
                    flat[(y * w + x) as usize] = true;
                }
            },
        );
        for (i, (r, f)) in rec.iter().zip(&flat).enumerate() {
            assert_eq!(
                unpack(*r).drawn,
                *f,
                "pixel {i} differs from the flat silhouette"
            );
        }
        let px = picture(bladder(), FRONT, w, h, Surface::Tissue);
        let mut colours: Vec<u32> = px.iter().copied().filter(|c| *c != 0).collect();
        assert!(
            colours.iter().all(|c| c >> 24 == 0xFF),
            "opaque colours only"
        );
        colours.sort_unstable();
        colours.dedup();
        assert!(colours.len() > 300, "only {} colours", colours.len());
    }

    #[test]
    fn row_split_gives_the_same_records() {
        let (w, h) = (300, 260);
        let p = prepare(colon(), AHEAD, w, h, Surface::Lining).unwrap();
        let mut whole = vec![[0u32; 2]; (w * h) as usize];
        p.records_rows(0, h, &mut whole);
        let mut parts = vec![[7u32; 2]; (w * h) as usize];
        let wu = w as usize;
        p.records_rows(0, 7, &mut parts[..7 * wu]);
        p.records_rows(7, 200, &mut parts[7 * wu..200 * wu]);
        p.records_rows(200, h, &mut parts[200 * wu..]);
        assert!(whole == parts);
    }

    #[test]
    fn bad_boxes_and_rows_never_panic() {
        let t = bladder();
        for (w, h) in [
            (0, 100),
            (100, 0),
            (-5, 100),
            (100, -5),
            (5000, 100),
            (100, 5000),
        ] {
            assert!(
                prepare(t, FRONT, w, h, Surface::Tissue).is_none(),
                "{w}x{h}"
            );
        }
        assert!(prepare(t, FRONT, 100, 100, Surface::Flat).is_none());
        assert!(prepare(
            t,
            View {
                wire: true,
                ..FRONT
            },
            100,
            100,
            Surface::Tissue
        )
        .is_none());
        let p = prepare(t, FRONT, 40, 30, Surface::Tissue).unwrap();
        // Rows outside the box, a reversed range and a short buffer.
        let mut out = vec![[9u32; 2]; 40 * 30];
        p.records_rows(-5, 0, &mut out);
        p.records_rows(30, 99, &mut out);
        p.records_rows(20, 10, &mut out);
        assert!(out.iter().all(|r| *r == [9, 9]));
        let mut short = vec![[9u32; 2]; 45];
        p.records_rows(0, 30, &mut short);
        assert!(short[40..].iter().all(|r| *r == [9, 9]), "no partial row");
        let mut px = vec![0u32; 3];
        shade_rows(&t.atlas, &out, &mut px);
    }

    #[test]
    fn near_wall_is_lit_far_lumen_dark() {
        let (w, h) = (480usize, 360usize);
        let px = picture(colon(), AHEAD, w as i32, h as i32, Surface::Lining);
        let lum = |c: u32| ((c >> 16) & 0xFF) + ((c >> 8) & 0xFF) + (c & 0xFF);
        let (mut ring, mut ring_n, mut mid, mut mid_n) = (0u64, 0u64, 0u64, 0u64);
        for y in 0..h {
            for x in 0..w {
                let l = u64::from(lum(px[y * w + x]));
                if x < 30 || x >= w - 30 || y < 30 || y >= h - 30 {
                    ring += l;
                    ring_n += 1;
                } else if x.abs_diff(w / 2) < 20 && y.abs_diff(h / 2) < 20 {
                    mid += l;
                    mid_n += 1;
                }
            }
        }
        assert!(
            ring / ring_n > 3 * (mid / mid_n).max(1),
            "{} vs {}",
            ring / ring_n,
            mid / mid_n
        );
    }

    /// Frame times on this host, printed (never asserted):
    /// `NXUI_VIEW3D_TIMING=1 cargo test ... view3d_frame_times -- --nocapture`.
    /// Baseline before 2026-12-13 (per-pixel texture, span output, same
    /// host): colon 1000x396 84 ms, 480x396 42 ms, bladder 1000x396 14 ms.
    #[test]
    fn view3d_frame_times() {
        if std::env::var("NXUI_VIEW3D_TIMING").is_err() {
            return;
        }
        for (name, t, s, v, w, h) in [
            ("colon", colon(), Surface::Lining, AHEAD, 1000, 396),
            ("colon", colon(), Surface::Lining, AHEAD, 480, 396),
            ("bladder", bladder(), Surface::Tissue, FRONT, 1000, 396),
        ] {
            let mut rec = vec![[0u32; 2]; (w * h) as usize];
            let mut px = vec![0u32; rec.len()];
            let mut best = [u128::MAX; 3];
            for _ in 0..10 {
                let t0 = std::time::Instant::now();
                let p = prepare(t, v, w, h, s).unwrap();
                let t1 = std::time::Instant::now();
                p.records_rows(0, h, &mut rec);
                let t2 = std::time::Instant::now();
                shade_rows(&t.atlas, &rec, &mut px);
                let t3 = std::time::Instant::now();
                for (b, d) in best.iter_mut().zip([t1 - t0, t2 - t1, t3 - t2]) {
                    *b = (*b).min(d.as_micros());
                }
            }
            eprintln!(
                "view3d {name} {w}x{h}: prepare {} us, records {} us, shade {} us, total {} us",
                best[0],
                best[1],
                best[2],
                best[0] + best[1] + best[2]
            );
        }
    }

    fn sha(px: &[u32]) -> String {
        let mut h = Sha256::new();
        for p in px {
            h.update(p.to_le_bytes());
        }
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    fn ppm(path: &std::path::Path, w: i32, pics: &[Vec<u32>]) {
        let h = pics[0].len() as i32 / w;
        let mut out = format!("P6\n{} {}\n255\n", w * pics.len() as i32, h).into_bytes();
        for y in 0..h {
            for pic in pics {
                for x in 0..w {
                    let c = pic[(y * w + x) as usize];
                    let c = if c == 0 { 0x0010_1820 } else { c };
                    out.extend_from_slice(&[(c >> 16) as u8, (c >> 8) as u8, c as u8]);
                }
            }
        }
        std::fs::write(path, out).unwrap();
    }

    /// The pictures, pinned.  They changed once on 2026-12-13 (baked,
    /// resampled texture); update the constants only on purpose, after a
    /// look at the dump: `NXUI_DUMP_VIEW3D_DIR=<dir>` writes them as PPM
    /// (the same views the old `NXUI_DUMP_COLON_PPM` / `NXUI_DUMP_PPM` used).
    #[test]
    fn pictures_are_pinned() {
        let c0 = picture(colon(), AHEAD, 480, 360, Surface::Lining);
        let c37 = picture(
            colon(),
            View { yaw: 37, ..AHEAD },
            480,
            360,
            Surface::Lining,
        );
        let b = picture(bladder(), FRONT, 360, 360, Surface::Tissue);
        if let Ok(dir) = std::env::var("NXUI_DUMP_VIEW3D_DIR") {
            let dir = std::path::Path::new(&dir);
            // `NXUI_DUMP_VIEW3D_BOX=1244x396` dumps the colon at another
            // box (the viewer template's is wide: the near wall is large).
            let (cw, ch) = std::env::var("NXUI_DUMP_VIEW3D_BOX")
                .ok()
                .and_then(|b| {
                    let (w, h) = b.split_once('x')?;
                    Some((w.parse().ok()?, h.parse().ok()?))
                })
                .unwrap_or((480, 360));
            let cv = |yaw, pitch, zoom| {
                picture(
                    colon(),
                    View {
                        yaw,
                        pitch,
                        zoom,
                        wire: false,
                    },
                    cw,
                    ch,
                    Surface::Lining,
                )
            };
            ppm(
                &dir.join("new_colon.ppm"),
                cw,
                &[cv(0, 0, 100), cv(70, 10, 100), cv(200, -10, 170)],
            );
            let bv = |yaw, pitch, zoom| {
                picture(
                    bladder(),
                    View {
                        yaw,
                        pitch,
                        zoom,
                        wire: false,
                    },
                    360,
                    360,
                    Surface::Tissue,
                )
            };
            ppm(
                &dir.join("new_bladder.ppm"),
                360,
                &[b.clone(), bv(150, 10, 100), bv(270, -25, 160)],
            );
        }
        let got = [sha(&c0), sha(&c37), sha(&b)];
        assert_eq!(got, PINNED, "new hashes: {got:#?}");
    }

    const PINNED: [&str; 3] = [
        "50b00f65b39700d32fb89c5a8981692bf3bfee38508046d8714e6212f611ce18",
        "a27bca526512f27553d7d1668d50ec6fd7c278e075e000cb15250b016b1ffa5b",
        "b905709bd03a1a919ecae74aed56c3b1e32dd47197f9aa062a1790b9f2c09625",
    ];
}

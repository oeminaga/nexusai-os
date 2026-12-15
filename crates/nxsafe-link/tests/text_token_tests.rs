//! Display text + display token tests (safety-link plan Task 6).  Parity
//! with the kernel's own formatting is pinned in tests/medical_gui_tests.rs
//! (`safety_link_parity`), which mounts the real kernel leaves.

use nxsafe_link::msg::{AlarmEntry, NumericEntry};
use nxsafe_link::table::AltDef;
use nxsafe_link::text::{convert, display_safe, fmt_x10};
use nxsafe_link::token::display_token;

#[test]
fn fmt_cases() {
    let mut b = [0u8; 16];
    for (v, d, want) in [
        (725, 0, "73"),
        (-725, 0, "-73"),
        (-4, 0, "0"),
        (0, 0, "0"),
        (368, 1, "36.8"),
        (-5, 1, "-0.5"),
        (0, 1, "0.0"),
        (368, 2, "36.80"),
        (368, 3, "36.800"),
        (368, 200, "36.800"), // more than 3 digits is treated as 3
        (i32::MIN, 1, "-214748364.8"),
        (i32::MIN, 3, "-214748364.800"),
        (i32::MAX, 0, "214748365"),
        (i32::MIN, 0, "-214748365"),
    ] {
        assert_eq!(fmt_x10(v, d, &mut b), want, "v={v} d={d}");
    }
}

#[test]
fn convert_cases() {
    let kpa = AltDef {
        label: "kPa",
        num: 133_322,
        den: 1_000_000,
        add_x10: 0,
        digits: 1,
    };
    let f = AltDef {
        label: "F",
        num: 9,
        den: 5,
        add_x10: 320,
        digits: 1,
    };
    assert_eq!(convert(1200, &kpa), 160); // 120 mmHg = 16.0 kPa
    assert_eq!(convert(370, &f), 986); // 37.0 C = 98.6 F
    assert_eq!(convert(-400, &f), -400); // -40 C = -40 F
    assert_eq!(convert(i32::MAX, &f), i32::MAX); // saturates
    assert_eq!(convert(i32::MIN, &f), i32::MIN);
    let broken = AltDef { den: 0, ..f };
    assert_eq!(convert(370, &broken), 370); // never divides by zero
}

#[test]
fn display_safe_cases() {
    let mut b = [0u8; 16];
    assert_eq!(display_safe("\u{b0}C", &mut b), "C");
    assert_eq!(display_safe("\u{b5}V", &mut b), "uV");
    assert_eq!(display_safe("\u{3bc}mol/L", &mut b), "umol/L");
    assert_eq!(display_safe("mL\u{b7}min", &mut b), "mL-min");
    assert_eq!(display_safe("mmHg", &mut b), "mmHg");
    // Truncates at a character boundary, never mid-character.
    assert_eq!(
        display_safe("1234567890123456789", &mut b),
        "1234567890123456"
    );
    assert_eq!(
        display_safe("123456789012345\u{e9}", &mut b),
        "123456789012345"
    );
}

#[test]
fn token_depends_on_what_was_shown() {
    let a = [
        AlarmEntry {
            alarm_id: 3,
            signal_idx: 7,
            priority: 3,
            flags: 0,
            onset_ms: 0,
            text: "ASYSTOLE",
        },
        AlarmEntry {
            alarm_id: 4,
            signal_idx: 9,
            priority: 2,
            flags: 0,
            onset_ms: 0,
            text: "SpO2 LOW 86 < 90",
        },
    ];
    let n = [
        NumericEntry {
            signal_idx: 7,
            part: 0xFF,
            quality: 0,
            value_x10: 720,
            text: "72",
            unit: "bpm",
        },
        NumericEntry {
            signal_idx: 9,
            part: 0xFF,
            quality: 0,
            value_x10: 970,
            text: "97",
            unit: "%",
        },
    ];
    let t = display_token(&a, 2, &n, 0b11);
    assert_ne!(t, display_token(&a, 1, &n, 0b11)); // one alarm did not fit
    assert_ne!(t, display_token(&a, 2, &n, 0b01)); // one numeric not drawn
    assert_ne!(t, display_token(&a, 2, &n, 0b10));
    let mut n2 = n;
    n2[0].text = "73";
    assert_ne!(t, display_token(&a, 2, &n2, 0b11)); // a different string was drawn
    let mut a2 = a;
    a2[0].text = "ASYSTOLE ";
    assert_ne!(t, display_token(&a2, 2, &n, 0b11));
    let mut n3 = n;
    n3[0].value_x10 = 999; // the token covers what is drawn, not the raw value
    assert_eq!(t, display_token(&a, 2, &n3, 0b11));
    assert_eq!(display_token(&a, 9, &n, 0b11), t); // clamped to the slice
    assert_eq!(display_token(&a, 2, &n, 0xFFFF), t); // mask bits past the slice ignored
                                                     // Colour comes from priority and quality, so they are covered too: a
                                                     // high-priority alarm drawn as low priority must not pass.
    let mut a3 = a;
    a3[0].priority = 1;
    assert_ne!(t, display_token(&a3, 2, &n, 0b11));
    let mut n4 = n;
    n4[1].quality = 1;
    assert_ne!(t, display_token(&a, 2, &n4, 0b11));
    // Field boundaries are unambiguous.
    let x = [NumericEntry {
        text: "7",
        unit: "2bpm",
        ..n[0]
    }];
    assert_ne!(
        display_token(&[], 0, &n[..1], 1),
        display_token(&[], 0, &x, 1)
    );
    // Nothing shown is still a defined value, and differs from something shown.
    assert_ne!(display_token(&[], 0, &[], 0), t);
}

// Alarm core (2026-11-17): alarm-bar text built on the MCU.
#[test]
fn alarm_text_cases() {
    use nxsafe_link::text::alarm_text;
    let mut b = [0u8; 32];
    assert_eq!(
        alarm_text("SpO2", 860, 900, true, 0, None, &mut b),
        "SpO2 LOW 86 < 90"
    );
    assert_eq!(
        alarm_text("HR ECG", 1305, 1200, false, 0, None, &mut b),
        "HR ECG HIGH 131 > 120"
    );
    let kpa = AltDef {
        label: "kPa",
        num: 133_322,
        den: 1_000_000,
        add_x10: 0,
        digits: 1,
    };
    assert_eq!(
        alarm_text("NIBP", 800, 900, true, 0, Some(&kpa), &mut b),
        "NIBP LOW 10.7 < 12.0 kPa"
    );
    // Longer than the wire cap: cut at a character boundary, never mid-character.
    let long = alarm_text(
        "A very long signal label \u{e9}\u{e9}\u{e9}\u{e9}\u{e9}",
        10,
        20,
        true,
        0,
        None,
        &mut b,
    );
    assert!(long.len() <= 32 && long.starts_with("A very long signal label "));
}

//! Host-side tests for the HID touch-digitizer report-descriptor walker and
//! report decoder in src/drivers/usb_hid.rs (usage page 0x0D). The parser is
//! pure and `#[path]`-included exactly like tests/kernel_unit_tests.rs does
//! for the other driver modules — no kernel image is needed.

#[allow(dead_code)]
#[path = "../src/drivers/usb_hid.rs"]
mod usb_hid;

use usb_hid::{
    decode_digitizer_report, extract_field, parse_digitizer_reports, DigitizerField,
    DigitizerReport,
};

/// Canonical single-finger USB touch-monitor descriptor (the shape Waveshare-
/// style HDMI touch monitors report): Report ID 1, a Digitizer-page Tip
/// Switch + In Range bit pair, 6 bits of constant padding, then absolute
/// 16-bit X and Y on the Generic Desktop page with logical range 0..4095.
/// Bit map of report payload (after the ID byte): tip @bit0, in-range @bit1,
/// pad @2..8, X @8..24, Y @24..40.
const TOUCH_MONITOR_WITH_ID: &[u8] = &[
    0x05, 0x0D, // Usage Page (Digitizer)
    0x09, 0x02, // Usage (Touch Screen)
    0xA1, 0x01, // Collection (Application)
    0x85, 0x01, //   Report ID (1)
    0x09, 0x20, //   Usage (Stylus)
    0xA1, 0x00, //   Collection (Physical)
    0x09, 0x42, //     Usage (Tip Switch)
    0x09, 0x32, //     Usage (In Range)
    0x15, 0x00, //     Logical Minimum (0)
    0x25, 0x01, //     Logical Maximum (1)
    0x95, 0x02, //     Report Count (2)
    0x75, 0x01, //     Report Size (1)
    0x81, 0x02, //     Input (Data,Var,Abs)
    0x95, 0x06, //     Report Count (6)
    0x81, 0x03, //     Input (Const,Var,Abs) — padding
    0x05, 0x01, //     Usage Page (Generic Desktop)
    0x09, 0x30, //     Usage (X)
    0x26, 0xFF, 0x0F, // Logical Maximum (4095)
    0x95, 0x01, //     Report Count (1)
    0x75, 0x10, //     Report Size (16)
    0x81, 0x02, //     Input (Data,Var,Abs)
    0x09, 0x31, //     Usage (Y)
    0x81, 0x02, //     Input (Data,Var,Abs)
    0xC0, //   End Collection
    0xC0, // End Collection
];

/// Same device class WITHOUT a Report ID item (reports carry no ID prefix),
/// 0..32767 logical range as seen on some panels.
const TOUCH_PAD_NO_ID: &[u8] = &[
    0x05, 0x0D, // Usage Page (Digitizer)
    0x09, 0x04, // Usage (Touch Pad)
    0xA1, 0x01, // Collection (Application)
    0x09, 0x22, //   Usage (Finger)
    0xA1, 0x00, //   Collection (Physical)
    0x09, 0x42, //     Usage (Tip Switch)
    0x15, 0x00, //     Logical Minimum (0)
    0x25, 0x01, //     Logical Maximum (1)
    0x75, 0x01, //     Report Size (1)
    0x95, 0x01, //     Report Count (1)
    0x81, 0x02, //     Input (Data,Var,Abs)
    0x95, 0x07, //     Report Count (7)
    0x81, 0x03, //     Input (Const) — padding
    0x05, 0x01, //     Usage Page (Generic Desktop)
    0x09, 0x30, //     Usage (X)
    0x26, 0xFF, 0x7F, // Logical Maximum (32767)
    0x75, 0x10, //     Report Size (16)
    0x95, 0x01, //     Report Count (1)
    0x81, 0x02, //     Input (Data,Var,Abs)
    0x09, 0x31, //     Usage (Y)
    0x81, 0x02, //     Input (Data,Var,Abs)
    0xC0, //   End Collection
    0xC0, // End Collection
];

/// Standard HID boot-mouse descriptor (relative X/Y + 3 buttons). Must NOT
/// be classified as a digitizer: its axes are Relative and it never touches
/// usage page 0x0D.
const BOOT_MOUSE: &[u8] = &[
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x02, // Usage (Mouse)
    0xA1, 0x01, // Collection (Application)
    0x09, 0x01, //   Usage (Pointer)
    0xA1, 0x00, //   Collection (Physical)
    0x05, 0x09, //     Usage Page (Buttons)
    0x19, 0x01, //     Usage Minimum (1)
    0x29, 0x03, //     Usage Maximum (3)
    0x15, 0x00, //     Logical Minimum (0)
    0x25, 0x01, //     Logical Maximum (1)
    0x95, 0x03, //     Report Count (3)
    0x75, 0x01, //     Report Size (1)
    0x81, 0x02, //     Input (Data,Var,Abs)
    0x95, 0x01, //     Report Count (1)
    0x75, 0x05, //     Report Size (5)
    0x81, 0x03, //     Input (Const) — padding
    0x05, 0x01, //     Usage Page (Generic Desktop)
    0x09, 0x30, //     Usage (X)
    0x09, 0x31, //     Usage (Y)
    0x15, 0x81, //     Logical Minimum (-127)
    0x25, 0x7F, //     Logical Maximum (127)
    0x75, 0x08, //     Report Size (8)
    0x95, 0x02, //     Report Count (2)
    0x81, 0x06, //     Input (Data,Var,REL)
    0xC0, //   End Collection
    0xC0, // End Collection
];

/// Standard HID boot-keyboard descriptor (8-byte boot report). Must NOT be
/// classified as a digitizer (no absolute X/Y at all).
const BOOT_KEYBOARD: &[u8] = &[
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x06, // Usage (Keyboard)
    0xA1, 0x01, // Collection (Application)
    0x05, 0x07, //   Usage Page (Key Codes)
    0x19, 0xE0, //   Usage Minimum (224)
    0x29, 0xE7, //   Usage Maximum (231)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x01, //   Logical Maximum (1)
    0x75, 0x01, //   Report Size (1)
    0x95, 0x08, //   Report Count (8)
    0x81, 0x02, //   Input (Data,Var,Abs) — modifier bits
    0x95, 0x01, //   Report Count (1)
    0x75, 0x08, //   Report Size (8)
    0x81, 0x01, //   Input (Const) — reserved byte
    0x95, 0x05, //   Report Count (5)
    0x75, 0x01, //   Report Size (1)
    0x05, 0x08, //   Usage Page (LEDs)
    0x19, 0x01, //   Usage Minimum (1)
    0x29, 0x05, //   Usage Maximum (5)
    0x91, 0x02, //   Output (Data,Var,Abs) — LEDs
    0x95, 0x01, //   Report Count (1)
    0x75, 0x03, //   Report Size (3)
    0x91, 0x01, //   Output (Const) — padding
    0x95, 0x06, //   Report Count (6)
    0x75, 0x08, //   Report Size (8)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x65, //   Logical Maximum (101)
    0x05, 0x07, //   Usage Page (Key Codes)
    0x19, 0x00, //   Usage Minimum (0)
    0x29, 0x65, //   Usage Maximum (101)
    0x81, 0x00, //   Input (Data,Array) — key array
    0xC0, // End Collection
];

#[test]
fn touch_monitor_with_id_parses() {
    let mut out = [DigitizerReport::default(); 2];
    let n = parse_digitizer_reports(TOUCH_MONITOR_WITH_ID, &mut out);
    assert_eq!(n, 1);
    let r = out[0];
    assert_eq!(r.report_id, 1);
    let tip = r.tip_switch.expect("tip switch");
    assert_eq!(
        tip,
        DigitizerField {
            bit_offset: 0,
            bit_size: 1,
            logical_min: 0,
            logical_max: 1,
        }
    );
    let x = r.x.expect("x axis");
    assert_eq!(
        x,
        DigitizerField {
            bit_offset: 8,
            bit_size: 16,
            logical_min: 0,
            logical_max: 4095,
        }
    );
    let y = r.y.expect("y axis");
    assert_eq!(
        y,
        DigitizerField {
            bit_offset: 24,
            bit_size: 16,
            logical_min: 0,
            logical_max: 4095,
        }
    );
    assert!(r.is_usable());
}

#[test]
fn touch_monitor_with_id_decodes_reports() {
    let mut out = [DigitizerReport::default(); 2];
    assert_eq!(parse_digitizer_reports(TOUCH_MONITOR_WITH_ID, &mut out), 1);
    let r = out[0];
    // [id, tip|in-range, xlo, xhi, ylo, yhi]
    let down = [0x01, 0x03, 0x34, 0x12, 0x78, 0x56];
    let s = decode_digitizer_report(&r, &down).expect("touch down");
    assert_eq!(s.x, 0x1234);
    assert_eq!(s.y, 0x5678);
    assert!(s.tip_down);
    // Tip lifted (X/Y typically stale but present).
    let up = [0x01, 0x00, 0x34, 0x12, 0x78, 0x56];
    let s = decode_digitizer_report(&r, &up).expect("touch up");
    assert!(!s.tip_down);
    // Wrong report ID → not ours.
    assert!(decode_digitizer_report(&r, &[0x02, 0x03, 0, 0, 0, 0]).is_none());
    // Truncated report → None, never a panic.
    assert!(decode_digitizer_report(&r, &[0x01, 0x03]).is_none());
    assert!(decode_digitizer_report(&r, &[]).is_none());
}

#[test]
fn touch_pad_without_id_parses_and_decodes() {
    let mut out = [DigitizerReport::default(); 2];
    let n = parse_digitizer_reports(TOUCH_PAD_NO_ID, &mut out);
    assert_eq!(n, 1);
    let r = out[0];
    assert_eq!(r.report_id, 0); // no ID prefix on the wire
    assert_eq!(r.x.unwrap().bit_offset, 8);
    assert_eq!(r.x.unwrap().logical_max, 32767);
    assert_eq!(r.y.unwrap().bit_offset, 24);
    assert_eq!(r.y.unwrap().logical_max, 32767);
    let s = decode_digitizer_report(&r, &[0x01, 0x00, 0x40, 0xFF, 0x7F]).expect("sample");
    assert_eq!(s.x, 0x4000);
    assert_eq!(s.y, 0x7FFF);
    assert!(s.tip_down);
    // No-ID layouts decode reports verbatim — even a leading byte that would
    // look like a report ID is payload.
    assert!(decode_digitizer_report(&r, &[0x02, 0x00, 0x00, 0x00, 0x00]).is_some());
}

#[test]
fn boot_mouse_is_not_a_digitizer() {
    let mut out = [DigitizerReport::default(); 2];
    assert_eq!(parse_digitizer_reports(BOOT_MOUSE, &mut out), 0);
}

#[test]
fn boot_keyboard_is_not_a_digitizer() {
    let mut out = [DigitizerReport::default(); 2];
    assert_eq!(parse_digitizer_reports(BOOT_KEYBOARD, &mut out), 0);
}

#[test]
fn garbage_and_truncated_descriptors_never_panic() {
    let mut out = [DigitizerReport::default(); 2];
    assert_eq!(parse_digitizer_reports(&[], &mut out), 0);
    assert_eq!(parse_digitizer_reports(&[0xFF; 64], &mut out), 0);
    // Valid prefix cut at every possible length.
    for cut in 0..TOUCH_MONITOR_WITH_ID.len() {
        let _ = parse_digitizer_reports(&TOUCH_MONITOR_WITH_ID[..cut], &mut out);
    }
    // A descriptor that is ONLY a long item.
    assert_eq!(
        parse_digitizer_reports(&[0xFE, 0x02, 0x00, 0xAA, 0xBB], &mut out),
        0
    );
    // A truncated long item header.
    assert_eq!(parse_digitizer_reports(&[0xFE], &mut out), 0);
}

#[test]
fn extract_field_bit_packing_and_sign() {
    // LSB-first packing across a byte boundary (HID 5.8).
    let payload = [0b1010_0110, 0b0000_0011];
    let f = DigitizerField {
        bit_offset: 4,
        bit_size: 6,
        logical_min: 0,
        logical_max: 63,
    };
    // bits 4..10 of the LE bitstream: 0,1,0,1,1,1 → 2+8+16+32 = 58
    assert_eq!(extract_field(&payload, &f), Some(58));
    // Negative logical minimum → two's-complement sign extension.
    let neg = DigitizerField {
        bit_offset: 0,
        bit_size: 8,
        logical_min: -128,
        logical_max: 127,
    };
    assert_eq!(extract_field(&[0xFF], &neg), Some(-1));
    assert_eq!(extract_field(&[0x7F], &neg), Some(127));
    // Out-of-range and zero-width fields are rejected.
    assert_eq!(
        extract_field(
            &[0x00],
            &DigitizerField {
                bit_offset: 7,
                bit_size: 2,
                logical_min: 0,
                logical_max: 1,
            }
        ),
        None
    );
    assert_eq!(
        extract_field(
            &[0x00],
            &DigitizerField {
                bit_offset: 0,
                bit_size: 0,
                logical_min: 0,
                logical_max: 0,
            }
        ),
        None
    );
}

#[test]
fn digitizer_layout_without_tip_reports_always_down() {
    // Capacitive panels without a Tip Switch usage only send reports while
    // touched; the decoder must treat every report as contact.
    let layout = DigitizerReport {
        report_id: 0,
        tip_switch: None,
        x: Some(DigitizerField {
            bit_offset: 0,
            bit_size: 16,
            logical_min: 0,
            logical_max: 4095,
        }),
        y: Some(DigitizerField {
            bit_offset: 16,
            bit_size: 16,
            logical_min: 0,
            logical_max: 4095,
        }),
    };
    let s = decode_digitizer_report(&layout, &[0x01, 0x00, 0x02, 0x00]).expect("sample");
    assert_eq!((s.x, s.y, s.tip_down), (1, 2, true));
}

#[test]
fn existing_boot_decoders_unchanged() {
    // The digitizer work must not disturb the fixed boot-protocol paths.
    let m = usb_hid::decode_boot_mouse(&[0x01, 0xFE, 0x03]).expect("boot mouse");
    assert_eq!((m.dx, m.dy, m.buttons), (-2, 3, 1));
    let m16 = usb_hid::decode_mouse_report(&[0x02, 0x00, 0x05, 0x00, 0xFB, 0xFF, 0x00, 0x00])
        .expect("16-bit mouse");
    assert_eq!((m16.dx, m16.dy, m16.buttons), (5, -5, 2));
    let prev = [0u8; 8];
    let mut cur = [0u8; 8];
    cur[2] = 0x04; // 'a'
    let mut diffs = [usb_hid::KeyDiff {
        code: 0,
        pressed: false,
    }; 20];
    let n = usb_hid::diff_keyboard_report(&prev, &cur, &mut diffs);
    assert_eq!(n, 1);
    assert_eq!((diffs[0].code, diffs[0].pressed), (30, true)); // KEY_A
}

// ─── descriptor_has_report_id (2026-10-26 report-protocol fallback) ─────────
//
// The xHCI/OHCI report-protocol keyboard fallback (SET_PROTOCOL(boot) STALL)
// may strip a 1-byte Report-ID prefix only when the descriptor actually
// declares Report IDs — these pin the walker the drivers rely on.

#[test]
fn report_id_detected_when_declared() {
    assert!(usb_hid::descriptor_has_report_id(TOUCH_MONITOR_WITH_ID));
}

#[test]
fn report_id_absent_when_not_declared() {
    assert!(!usb_hid::descriptor_has_report_id(TOUCH_PAD_NO_ID));
}

#[test]
fn report_id_absent_in_empty_or_truncated_descriptors() {
    assert!(!usb_hid::descriptor_has_report_id(&[]));
    // A bare 0x85 prefix with no payload byte is truncated, not a Report ID.
    assert!(!usb_hid::descriptor_has_report_id(&[0x85]));
    // Truncated mid-item after a valid Usage Page: still no ID.
    assert!(!usb_hid::descriptor_has_report_id(&[0x05, 0x0D, 0x95]));
}

#[test]
fn report_id_detected_past_other_items() {
    // Boot-keyboard-shaped descriptor: usage page + collection, THEN the ID.
    const KBD_WITH_LATE_ID: &[u8] = &[
        0x05, 0x01, // Usage Page (Generic Desktop)
        0x09, 0x06, // Usage (Keyboard)
        0xA1, 0x01, // Collection (Application)
        0x85, 0x02, //   Report ID (2)
        0x75, 0x08, //   Report Size (8)
        0xC0, // End Collection
    ];
    assert!(usb_hid::descriptor_has_report_id(KBD_WITH_LATE_ID));
}

#[test]
fn config_interface_class_lookup() {
    // config header, then a video-control interface (class 0x0E) and an
    // audio interface (class 1); 2026-12-07, the webcam-on-OHCI hint.
    let mut cfg = vec![9, 2, 0, 0, 2, 1, 0, 0x80, 250];
    cfg.extend_from_slice(&[9, 4, 0, 0, 1, 0x0E, 1, 0, 0]);
    cfg.extend_from_slice(&[9, 4, 1, 0, 0, 0x01, 1, 0, 0]);
    assert!(usb_hid::config_has_interface_class(&cfg, 0x0E));
    assert!(usb_hid::config_has_interface_class(&cfg, 0x01));
    assert!(!usb_hid::config_has_interface_class(&cfg, 0x03));
    // Cut short inside the first interface, zero-length descriptor, empty.
    assert!(!usb_hid::config_has_interface_class(&cfg[..13], 0x0E));
    assert!(!usb_hid::config_has_interface_class(
        &[0, 4, 0, 0, 0, 0x0E],
        0x0E
    ));
    assert!(!usb_hid::config_has_interface_class(&[], 0x0E));
}

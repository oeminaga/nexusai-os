#![allow(dead_code)]

//! USB HID (Human Interface Device) descriptor parsing.
//!
//! Pure parsing logic for USB device descriptors and HID boot-mode interfaces.
//! No hardware dependencies — fully host-testable.

pub const HID_PROTOCOL_KEYBOARD: u8 = 1;
pub const HID_PROTOCOL_MOUSE: u8 = 2;

#[derive(Debug, Clone, Copy)]
pub struct DeviceDesc {
    pub max_packet0: u8,
    pub vendor: u16,
    pub product: u16,
    pub num_configs: u8,
}

/// Parse a USB device descriptor.
///
/// Returns `None` if:
/// - buffer length < 18
/// - bLength < 18
/// - bDescriptorType != 1
///
/// Otherwise extracts:
/// - max_packet0 from offset 7
/// - vendor from offset 8-9 (little-endian)
/// - product from offset 10-11 (little-endian)
/// - num_configs from offset 17
pub fn parse_device_desc(b: &[u8]) -> Option<DeviceDesc> {
    if b.len() < 18 || b[0] < 18 || b[1] != 1 {
        return None;
    }
    Some(DeviceDesc {
        max_packet0: b[7],
        vendor: u16::from_le_bytes([b[8], b[9]]),
        product: u16::from_le_bytes([b[10], b[11]]),
        num_configs: b[17],
    })
}

#[derive(Debug, Clone, Copy)]
pub struct InterfaceInfo {
    pub iface_num: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub ep_in_addr: u8,
    pub ep_in_interval: u8,
    pub ep_in_max_packet: u16,
}

/// Find the first HID boot-mode interface in a configuration descriptor stream.
///
/// Walks the TLV (tag-length-value) descriptor stream, looking for:
/// - Interface descriptor (type 0x04) with:
///   - class == 3 (HID)
///   - subclass == 1 (boot)
///   - protocol in {1, 2} (keyboard or mouse)
/// - Followed by an Endpoint descriptor (type 0x05) with:
///   - addr & 0x80 != 0 (IN direction)
///   - bmAttributes & 0x03 == 0x03 (interrupt transfer)
///
/// Returns the `InterfaceInfo` with the endpoint details filled in.
/// Returns `None` if no matching interface+endpoint pair is found.
pub fn find_hid_boot_interface(cfg: &[u8]) -> Option<InterfaceInfo> {
    let mut i = 0usize;
    let mut cur: Option<InterfaceInfo> = None;
    while i + 2 <= cfg.len() {
        let len = cfg[i] as usize;
        if len == 0 || i + len > cfg.len() {
            break;
        }
        let dtype = cfg[i + 1];
        if dtype == 0x04 && len >= 9 {
            let class = cfg[i + 5];
            let subclass = cfg[i + 6];
            let protocol = cfg[i + 7];
            if class == 3 && subclass == 1 && (protocol == 1 || protocol == 2) {
                cur = Some(InterfaceInfo {
                    iface_num: cfg[i + 2],
                    class,
                    subclass,
                    protocol,
                    ep_in_addr: 0,
                    ep_in_interval: 0,
                    ep_in_max_packet: 0,
                });
            } else {
                cur = None;
            }
        } else if dtype == 0x05 && len >= 7 {
            if let Some(ref mut info) = cur {
                let addr = cfg[i + 2];
                let attr = cfg[i + 3];
                if addr & 0x80 != 0 && attr & 0x03 == 0x03 {
                    info.ep_in_addr = addr;
                    info.ep_in_max_packet = u16::from_le_bytes([cfg[i + 4], cfg[i + 5]]);
                    info.ep_in_interval = cfg[i + 6];
                    return cur;
                }
            }
        }
        i += len;
    }
    None
}

/// Find ALL HID boot interfaces (each with its interrupt-IN endpoint) in a
/// configuration descriptor, into `out`. Returns the count written (≤ out.len).
/// Used for composite devices (e.g. a keyboard+mouse combo receiver).
pub fn find_hid_boot_interfaces(cfg: &[u8], out: &mut [InterfaceInfo]) -> usize {
    let mut i = 0usize;
    let mut cur: Option<InterfaceInfo> = None;
    let mut n = 0usize;
    while i + 2 <= cfg.len() && n < out.len() {
        let len = cfg[i] as usize;
        if len == 0 || i + len > cfg.len() {
            break;
        }
        let dtype = cfg[i + 1];
        if dtype == 0x04 && len >= 9 {
            let class = cfg[i + 5];
            let subclass = cfg[i + 6];
            let protocol = cfg[i + 7];
            if class == 3 && subclass == 1 && (protocol == 1 || protocol == 2) {
                cur = Some(InterfaceInfo {
                    iface_num: cfg[i + 2],
                    class,
                    subclass,
                    protocol,
                    ep_in_addr: 0,
                    ep_in_interval: 0,
                    ep_in_max_packet: 0,
                });
            } else {
                cur = None;
            }
        } else if dtype == 0x05 && len >= 7 {
            // 2026-08-21: endpoint ORDER within an interface is arbitrary per
            // USB 2.0 §9.6.5 — keyboards commonly declare the interrupt-OUT
            // LED endpoint BEFORE the interrupt-IN report endpoint. The old
            // `cur.take()` here consumed the pending interface on ANY
            // endpoint, so a leading OUT endpoint silently discarded it and
            // the following IN endpoint was then seen with cur == None: the
            // keyboard interface vanished from enumeration while mice (no
            // OUT endpoint) were unaffected. Only an IN+interrupt endpoint
            // finalizes the interface; `cur` survives anything else.
            if let Some(info) = cur.as_mut() {
                let addr = cfg[i + 2];
                let attr = cfg[i + 3];
                if addr & 0x80 != 0 && attr & 0x03 == 0x03 {
                    info.ep_in_addr = addr;
                    info.ep_in_max_packet = u16::from_le_bytes([cfg[i + 4], cfg[i + 5]]);
                    info.ep_in_interval = cfg[i + 6];
                    out[n] = *info;
                    n += 1;
                    cur = None;
                }
            }
        }
        i += len;
    }
    n
}

/// True when a configuration descriptor (possibly cut short) declares an
/// interface of `class` (bInterfaceClass). Used only to name what a device
/// is when no driver takes it, e.g. 0x0E = video.
pub fn config_has_interface_class(cfg: &[u8], class: u8) -> bool {
    let mut i = 0usize;
    while i + 2 <= cfg.len() {
        let len = cfg[i] as usize;
        if len < 2 {
            break;
        }
        if cfg[i + 1] == 0x04 && len >= 9 && i + 6 <= cfg.len() && cfg[i + 5] == class {
            return true;
        }
        i += len;
    }
    false
}
/// Find ALL HID (class 3) interfaces with an interrupt-IN endpoint, regardless
/// of boot subclass — covers combo devices whose mouse is a non-boot HID
/// interface. `protocol` (0/1/2) and `subclass` (1=boot) are recorded so the
/// caller can pick boot vs report protocol + the right report decoder.
pub fn find_hid_interfaces(cfg: &[u8], out: &mut [InterfaceInfo]) -> usize {
    let mut i = 0usize;
    let mut cur: Option<InterfaceInfo> = None;
    let mut n = 0usize;
    while i + 2 <= cfg.len() && n < out.len() {
        let len = cfg[i] as usize;
        if len == 0 || i + len > cfg.len() {
            break;
        }
        let dtype = cfg[i + 1];
        if dtype == 0x04 && len >= 9 {
            let class = cfg[i + 5];
            if class == 3 {
                cur = Some(InterfaceInfo {
                    iface_num: cfg[i + 2],
                    class,
                    subclass: cfg[i + 6],
                    protocol: cfg[i + 7],
                    ep_in_addr: 0,
                    ep_in_interval: 0,
                    ep_in_max_packet: 0,
                });
            } else {
                cur = None;
            }
        } else if dtype == 0x05 && len >= 7 {
            // 2026-08-21: endpoint ORDER within an interface is arbitrary per
            // USB 2.0 §9.6.5 — keyboards commonly declare the interrupt-OUT
            // LED endpoint BEFORE the interrupt-IN report endpoint. The old
            // `cur.take()` here consumed the pending interface on ANY
            // endpoint, so a leading OUT endpoint silently discarded it and
            // the following IN endpoint was then seen with cur == None: the
            // keyboard interface vanished from enumeration while mice (no
            // OUT endpoint) were unaffected. Only an IN+interrupt endpoint
            // finalizes the interface; `cur` survives anything else.
            if let Some(info) = cur.as_mut() {
                let addr = cfg[i + 2];
                let attr = cfg[i + 3];
                if addr & 0x80 != 0 && attr & 0x03 == 0x03 {
                    info.ep_in_addr = addr;
                    info.ep_in_max_packet = u16::from_le_bytes([cfg[i + 4], cfg[i + 5]]);
                    info.ep_in_interval = cfg[i + 6];
                    out[n] = *info;
                    n += 1;
                    cur = None;
                }
            }
        }
        i += len;
    }
    n
}

/// Maps a HID keyboard usage ID to a Linux evdev keycode.
///
/// Comprehensive: letters, digits, symbols, F1–F12, navigation, and the keypad
/// (numpad). Returns `None` for unmapped usages. The console layer
/// (`scancode_to_bytes`) turns these evdev codes into characters per layout.
pub fn hid_usage_to_evdev(usage: u8) -> Option<u16> {
    // Letters a..z = usage 0x04..0x1D → evdev a=30,b=48,…
    const LETTERS: [u16; 26] = [
        30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17,
        45, 21, 44,
    ];
    Some(match usage {
        0x04..=0x1D => LETTERS[(usage - 0x04) as usize],
        0x1E..=0x26 => 2 + (usage - 0x1E) as u16, // '1'..'9' → KEY_1(2)..KEY_9(10)
        0x27 => 11,                               // '0' → KEY_0
        0x28 => 28,                               // Enter
        0x29 => 1,                                // Esc
        0x2A => 14,                               // Backspace
        0x2B => 15,                               // Tab
        0x2C => 57,                               // Space
        0x2D => 12,                               // - _
        0x2E => 13,                               // = +
        0x2F => 26,                               // [ {
        0x30 => 27,                               // ] }
        0x31 => 43,                               // \ |
        0x32 => 43,                               // non-US # ~
        0x33 => 39,                               // ; :
        0x34 => 40,                               // ' "
        0x35 => 41,                               // ` ~
        0x36 => 51,                               // , <
        0x37 => 52,                               // . >
        0x38 => 53,                               // / ?
        0x39 => 58,                               // CapsLock
        0x3A..=0x43 => 59 + (usage - 0x3A) as u16, // F1..F10 = 59..68
        0x44 => 87,                               // F11
        0x45 => 88,                               // F12
        0x46 => 99,                               // PrintScreen
        0x47 => 70,                               // ScrollLock
        0x48 => 119,                              // Pause
        0x49 => 110,                              // Insert
        0x4A => 102,                              // Home
        0x4B => 104,                              // PageUp
        0x4C => 111,                              // Delete
        0x4D => 107,                              // End
        0x4E => 109,                              // PageDown
        0x4F => 106,                              // Right
        0x50 => 105,                              // Left
        0x51 => 108,                              // Down
        0x52 => 103,                              // Up
        0x53 => 69,                               // NumLock
        0x54 => 98,                               // KP /
        0x55 => 55,                               // KP *
        0x56 => 74,                               // KP -
        0x57 => 78,                               // KP +
        0x58 => 96,                               // KP Enter
        0x59 => 79,                               // KP 1
        0x5A => 80,                               // KP 2
        0x5B => 81,                               // KP 3
        0x5C => 75,                               // KP 4
        0x5D => 76,                               // KP 5
        0x5E => 77,                               // KP 6
        0x5F => 71,                               // KP 7
        0x60 => 72,                               // KP 8
        0x61 => 73,                               // KP 9
        0x62 => 82,                               // KP 0
        0x63 => 83,                               // KP .
        0x64 => 86,                               // non-US \ |
        0x65 => 127,                              // Application/Menu
        _ => return None,
    })
}

/// Represents a mouse movement and button state from a HID boot-mode mouse report.
#[derive(Debug, Clone, Copy)]
pub struct MouseMove {
    pub dx: i32,
    pub dy: i32,
    pub buttons: u8,
}

/// Decode a 3-byte HID boot-mode mouse report.
///
/// Input format:
/// - byte 0: button bitmap (bit 0 = left, bit 1 = right, bit 2 = middle; masked to 0x07)
/// - byte 1: dx (signed 8-bit)
/// - byte 2: dy (signed 8-bit)
///
/// Returns `None` if buffer is shorter than 3 bytes.
pub fn decode_boot_mouse(buf: &[u8]) -> Option<MouseMove> {
    if buf.len() < 3 {
        return None;
    }
    Some(MouseMove {
        dx: buf[1] as i8 as i32,
        dy: buf[2] as i8 as i32,
        buttons: buf[0] & 0x07,
    })
}

/// Decode a mouse report of either common wire format.
///
/// - 3–5 bytes: HID boot protocol — `[buttons, dx:i8, dy:i8, (wheel), …]`.
/// - 6+ bytes: the widespread 16-bit report-protocol layout many wireless
///   combo receivers keep sending even after SET_PROTOCOL(boot) STALLs
///   (seen on-board: Holtek 0x04D9 receiver, 8-byte reports) —
///   `[buttons, 0, dx:i16le, dy:i16le, (wheel…)]`.
///
/// Returns `None` for buffers under 3 bytes.
pub fn decode_mouse_report(buf: &[u8]) -> Option<MouseMove> {
    if buf.len() >= 6 {
        return Some(MouseMove {
            dx: i16::from_le_bytes([buf[2], buf[3]]) as i32,
            dy: i16::from_le_bytes([buf[4], buf[5]]) as i32,
            buttons: buf[0] & 0x07,
        });
    }
    decode_boot_mouse(buf)
}

/// Represents a single key press or release event.
#[derive(Debug, Clone, Copy)]
pub struct KeyDiff {
    pub code: u16,
    pub pressed: bool,
}

/// Compares two 8-byte HID boot keyboard reports and emits press/release events.
///
/// Input format:
/// - byte 0: modifier bitmap (bits 0–7 for ctrl/shift/alt/meta and right variants)
/// - byte 1: reserved (always 0)
/// - bytes 2–7: up to 6 key usage codes (0x00 = released/not pressed)
///
/// Output:
/// - `out`: array to store emitted `KeyDiff` events (capacity 20 = 8 modifier changes +
///   6 presses + 6 releases); a defensive bounds guard prevents overflow if logic changes.
/// - Returns: number of events written to `out`
///
/// Emits:
/// 1. Modifier state changes (up to 8)
/// 2. New key presses (from cur but not in prev, up to 6)
/// 3. Key releases (from prev but not in cur, up to 6)
pub fn diff_keyboard_report(prev: &[u8; 8], cur: &[u8; 8], out: &mut [KeyDiff; 20]) -> usize {
    const MODS: [(u8, u16); 8] = [
        (0, 29),  // LEFTCTRL
        (1, 42),  // LEFTSHIFT
        (2, 56),  // LEFTALT
        (3, 125), // LEFTMETA
        (4, 97),  // RIGHTCTRL
        (5, 54),  // RIGHTSHIFT
        (6, 100), // RIGHTALT
        (7, 126), // RIGHTMETA
    ];
    let mut n = 0;

    // Emit modifier changes
    for &(bit, ev) in MODS.iter() {
        let was = prev[0] & (1 << bit) != 0;
        let now = cur[0] & (1 << bit) != 0;
        if was != now {
            if n >= out.len() {
                return n;
            }
            out[n] = KeyDiff {
                code: ev,
                pressed: now,
            };
            n += 1;
        }
    }

    // Emit new key presses
    for &u in cur[2..8].iter().filter(|&&u| u >= 0x04) {
        if !prev[2..8].contains(&u) {
            if let Some(ev) = hid_usage_to_evdev(u) {
                if n >= out.len() {
                    return n;
                }
                out[n] = KeyDiff {
                    code: ev,
                    pressed: true,
                };
                n += 1;
            }
        }
    }

    // Emit key releases
    for &u in prev[2..8].iter().filter(|&&u| u >= 0x04) {
        if !cur[2..8].contains(&u) {
            if let Some(ev) = hid_usage_to_evdev(u) {
                if n >= out.len() {
                    return n;
                }
                out[n] = KeyDiff {
                    code: ev,
                    pressed: false,
                };
                n += 1;
            }
        }
    }

    n
}

// ─── HID report-descriptor walker: touch digitizers (usage page 0x0D) ──────
//
// Phase 3 of the touch-monitor plan: USB touch monitors are HID digitizers
// (usage page 0x0D) that do NOT speak the mouse boot protocol — their
// interrupt reports are absolute X/Y + a Tip Switch bit at positions only the
// HID report descriptor describes. The walker below is the minimal subset of
// HID 1.11 §6.2.2 needed to find those fields: short items only, tracking the
// global state (usage page, logical min/max, report size/count, report ID)
// and the local usage list, mapping usages onto bit offsets at each Input
// main item. Fixed-size accumulators, no heap, no crate deps so this file
// stays `#[path]`-includable from the host test targets.
//
// Scope deliberately excluded (irrelevant for single-touch demotion, which is
// what the GUI consumes): multi-finger contacts beyond the FIRST finger of a
// report (we record the first Tip Switch / X / Y seen per report ID), Usage
// Minimum/Maximum ranges (digitizer monitors enumerate Tip Switch, X, Y as
// individual Usage items — the boot-mouse fixture proves ranges are safely
// ignored), Output/Feature report bit spaces (we decode Input reports only),
// and physical/unit scaling (logical units map straight onto the screen).

pub const USAGE_PAGE_GENERIC_DESKTOP: u16 = 0x01;
pub const USAGE_PAGE_DIGITIZER: u16 = 0x0D;
/// Digitizer page usage: Tip Switch (contact is touching).
pub const USAGE_DIGITIZER_TIP_SWITCH: u16 = 0x42;
/// Generic-desktop page usages used by digitizers for the absolute axes.
pub const USAGE_DESKTOP_X: u16 = 0x30;
pub const USAGE_DESKTOP_Y: u16 = 0x31;

/// Whether a HID report descriptor declares any Report ID (HID 1.11 §6.2.2.7
/// Global item, tag 8 — short prefix 0x85 for a 1-byte ID). Devices with
/// Report IDs prefix every interrupt report with the 1-byte ID, shifting
/// every boot-protocol field right by one byte.
///
/// 2026-10-26: exists for the report-protocol keyboard fallback in the
/// xHCI/OHCI poll paths — a boot-capable keyboard whose SET_PROTOCOL(boot)
/// STALLed stays in REPORT protocol (the 2026-09-25 OHCI "enumerates but no
/// keystrokes" incident, Holtek 04D9:FC61), and only when the descriptor
/// declares a Report ID may the driver strip a 1-byte prefix before feeding
/// the boot-protocol differ. Same short-item walk idiom as
/// `parse_digitizer_reports`; long items are skipped (IDs never live there).
pub fn descriptor_has_report_id(desc: &[u8]) -> bool {
    let mut i = 0usize;
    while i < desc.len() {
        let b = desc[i];
        if b == 0xFE {
            // Long item (HID 6.2.2.3): prefix, bDataSize, bLongItemTag, data.
            if i + 2 > desc.len() {
                break;
            }
            i += 3 + desc[i + 1] as usize;
            continue;
        }
        let size = match b & 0x03 {
            0 => 0usize,
            1 => 1,
            2 => 2,
            _ => 4,
        };
        if i + 1 + size > desc.len() {
            break; // truncated descriptor: answer from what was walked
        }
        let ty = (b >> 2) & 0x03;
        let tag = (b >> 4) & 0x0F;
        if ty == 1 && tag == 8 {
            return true; // Global item, Report ID
        }
        i += 1 + size;
    }
    false
}

/// One extracted field inside a digitizer Input report: the absolute BIT
/// position within the report payload (bit 0 = first payload bit, i.e. AFTER
/// any 1-byte Report ID prefix), the field width in bits, and the logical
/// value range the device reports (used by the caller to scale onto the
/// screen).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DigitizerField {
    pub bit_offset: u16,
    pub bit_size: u8,
    pub logical_min: i32,
    pub logical_max: i32,
}

/// Layout of one touch-digitizer Input report extracted from a HID report
/// descriptor. `report_id == 0` means the descriptor declares no Report ID
/// item, so reports arrive WITHOUT a 1-byte ID prefix.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DigitizerReport {
    pub report_id: u8,
    pub tip_switch: Option<DigitizerField>,
    pub x: Option<DigitizerField>,
    pub y: Option<DigitizerField>,
}

impl DigitizerReport {
    /// Usable for touch injection only when both absolute axes were found.
    pub fn is_usable(&self) -> bool {
        self.x.is_some() && self.y.is_some()
    }
}

/// Per-report-ID accumulator used while walking the descriptor.
#[derive(Clone, Copy, Default)]
struct ReportAcc {
    id: u8,
    claimed: bool,
    bit_cursor: u16,
    tip: Option<DigitizerField>,
    x: Option<DigitizerField>,
    y: Option<DigitizerField>,
}

/// Sign-extend a short-item payload of `size` bytes (HID logical minimum can
/// be negative; usages and pages are taken unsigned).
fn item_value_signed(val: u32, size: usize) -> i32 {
    match size {
        1 => val as u8 as i8 as i32,
        2 => val as u16 as i16 as i32,
        _ => val as i32,
    }
}

/// Walk a HID report descriptor and extract every Input report that looks
/// like a touch digitizer (absolute X AND absolute Y, plus evidence the
/// descriptor uses the Digitizer usage page — a Tip Switch usage counts).
/// Writes up to `out.len()` layouts and returns how many were written.
///
/// Boot mouse/keyboard descriptors never qualify: boot mice declare X/Y
/// RELATIVE (Input flag bit2 set) so their axes are never recorded, and
/// keyboards declare no X/Y at all.
pub fn parse_digitizer_reports(desc: &[u8], out: &mut [DigitizerReport]) -> usize {
    let mut accs: [ReportAcc; 4] = [ReportAcc::default(); 4];
    let mut usage_page: u16 = 0;
    let mut logical_min: i32 = 0;
    let mut logical_max: i32 = 0;
    let mut report_size: u32 = 0;
    let mut report_count: u32 = 0;
    let mut cur_id: u8 = 0;
    // Local usage list: (page, usage) pairs pending since the last Main item.
    // The page is captured at Usage-item time because digitizer collections
    // switch pages mid-collection (0x0D for Tip Switch, then 0x01 for X/Y).
    let mut usage_pages: [u16; 8] = [0; 8];
    let mut usages: [u16; 8] = [0; 8];
    let mut n_usages: usize = 0;
    let mut saw_digitizer_page = false;

    let mut i = 0usize;
    while i < desc.len() {
        let b = desc[i];
        if b == 0xFE {
            // Long item (HID 6.2.2.3): prefix, bDataSize, bLongItemTag, data.
            // Nothing a digitizer needs lives in long items — skip.
            if i + 2 > desc.len() {
                break;
            }
            i += 3 + desc[i + 1] as usize;
            continue;
        }
        let size = match b & 0x03 {
            0 => 0usize,
            1 => 1,
            2 => 2,
            _ => 4,
        };
        if i + 1 + size > desc.len() {
            break; // truncated descriptor: keep whatever was parsed so far
        }
        let ty = (b >> 2) & 0x03;
        let tag = (b >> 4) & 0x0F;
        let mut val: u32 = 0;
        for k in 0..size {
            val |= (desc[i + 1 + k] as u32) << (8 * k);
        }
        match ty {
            1 => {
                // Global items.
                match tag {
                    0 => {
                        // Usage Page. A 4-byte value is an extended usage:
                        // page in the high half (HID 6.2.2.8).
                        usage_page = if size == 4 {
                            (val >> 16) as u16
                        } else {
                            (val & 0xFFFF) as u16
                        };
                        if usage_page == USAGE_PAGE_DIGITIZER {
                            saw_digitizer_page = true;
                        }
                    }
                    1 => logical_min = item_value_signed(val, size),
                    2 => logical_max = item_value_signed(val, size),
                    7 => report_size = val,
                    8 => cur_id = val as u8, // Report ID: subsequent items join that report
                    9 => report_count = val,
                    _ => {}
                }
            }
            2 => {
                // Local items: only individual Usages matter (Usage Minimum/
                // Maximum ranges are not expanded — digitizer monitors declare
                // Tip Switch, X, Y as single Usages; ranges are ignored, which
                // also keeps boot-mouse button ranges from mapping anywhere).
                if tag == 0 && n_usages < usages.len() {
                    // A 4-byte Usage value is an EXTENDED usage carrying its
                    // own page in the high half (HID 6.2.2.8); shorter items
                    // inherit the current global usage page.
                    usage_pages[n_usages] = if size == 4 {
                        (val >> 16) as u16
                    } else {
                        usage_page
                    };
                    usages[n_usages] = (val & 0xFFFF) as u16;
                    n_usages += 1;
                }
            }
            0 => {
                // Main items. Input(8) consumes the local state; Collection
                // (10) / End Collection(12) consume the pending usages too
                // (the collection's own usage, e.g. Touch Screen) so they can
                // never leak into the next Input's field mapping.
                if tag == 8 {
                    // Find-or-create the accumulator for the current report ID.
                    let mut slot: Option<usize> = None;
                    for (a, acc) in accs.iter().enumerate() {
                        if acc.claimed && acc.id == cur_id {
                            slot = Some(a);
                            break;
                        }
                        if !acc.claimed && slot.is_none() {
                            slot = Some(a);
                        }
                    }
                    if let Some(a) = slot {
                        let acc = &mut accs[a];
                        if !acc.claimed {
                            acc.claimed = true;
                            acc.id = cur_id;
                        }
                        // Input flags (HID 6.2.2.5): bit0 Constant, bit1
                        // Variable, bit2 Relative. Touch axes/buttons are
                        // Data+Absolute; Constant (padding) and Relative
                        // (mouse!) fields are never recorded.
                        let is_data = val & 0x01 == 0;
                        let is_abs = val & 0x04 == 0;
                        let base = acc.bit_cursor;
                        let cnt = report_count.min(8) as usize;
                        if is_data && is_abs && report_size > 0 {
                            for f in 0..cnt {
                                if f >= n_usages {
                                    break; // no usage mapping for the rest
                                }
                                let field = DigitizerField {
                                    bit_offset: base.saturating_add(
                                        (f as u16).saturating_mul(report_size as u16),
                                    ),
                                    bit_size: report_size.min(255) as u8,
                                    logical_min,
                                    logical_max,
                                };
                                match (usage_pages[f], usages[f]) {
                                    // First finger wins (single-touch
                                    // demotion): later contacts' Tip/X/Y do
                                    // not overwrite.
                                    (USAGE_PAGE_DIGITIZER, USAGE_DIGITIZER_TIP_SWITCH) => {
                                        if acc.tip.is_none() {
                                            acc.tip = Some(field);
                                        }
                                    }
                                    (USAGE_PAGE_GENERIC_DESKTOP, USAGE_DESKTOP_X) => {
                                        if acc.x.is_none() {
                                            acc.x = Some(field);
                                        }
                                    }
                                    (USAGE_PAGE_GENERIC_DESKTOP, USAGE_DESKTOP_Y) => {
                                        if acc.y.is_none() {
                                            acc.y = Some(field);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        acc.bit_cursor = acc.bit_cursor.saturating_add(
                            report_size.saturating_mul(report_count).min(0xFFFF) as u16,
                        );
                    }
                    n_usages = 0;
                } else {
                    n_usages = 0;
                }
            }
            _ => {}
        }
        i += 1 + size;
    }

    // A report qualifies as a digitizer when it has BOTH absolute axes and
    // the descriptor showed digitizer evidence (Tip Switch usage or the
    // usage page 0x0D anywhere). The page test alone would misclassify a
    // hypothetical absolute-mouse descriptor that shares a report with
    // digitizer content; requiring X+Y keeps boot/report mice out (relative
    // axes) and keyboards out (no axes).
    let mut n = 0usize;
    for acc in accs.iter() {
        if n >= out.len() {
            break;
        }
        if !acc.claimed {
            continue;
        }
        let has_axes = acc.x.is_some() && acc.y.is_some();
        let digitizer_evidence = acc.tip.is_some() || saw_digitizer_page;
        if has_axes && digitizer_evidence {
            out[n] = DigitizerReport {
                report_id: acc.id,
                tip_switch: acc.tip,
                x: acc.x,
                y: acc.y,
            };
            n += 1;
        }
    }
    n
}

/// Extract a field from a report payload, LSB-first bit packing (HID 5.8 /
/// 6.2.2.5 — the least-significant bit of the first byte is field bit 0).
/// Values whose logical minimum is negative are two's-complement
/// sign-extended within the field width. None when the field does not fit
/// the payload or is wider than 32 bits.
pub fn extract_field(payload: &[u8], f: &DigitizerField) -> Option<i32> {
    let size = f.bit_size as usize;
    if size == 0 || size > 32 {
        return None;
    }
    let off = f.bit_offset as usize;
    if off + size > payload.len() * 8 {
        return None;
    }
    let mut v: u32 = 0;
    for k in 0..size {
        let bit = (payload[(off + k) / 8] >> ((off + k) % 8)) & 1;
        v |= (bit as u32) << k;
    }
    let mut out = v as i32;
    if f.logical_min < 0 && size < 32 && v & (1u32 << (size - 1)) != 0 {
        out = v as i32 - (1i32 << size);
    }
    Some(out)
}

/// One decoded digitizer sample: logical X/Y in the descriptor's logical
/// units (scale with the fields' logical_max), plus the tip-switch state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DigitizerSample {
    pub x: i32,
    pub y: i32,
    pub tip_down: bool,
}

/// Decode one interrupt report against a parsed digitizer layout. When the
/// layout carries a report ID, the report's first byte must match it and is
/// skipped. A layout WITHOUT a Tip Switch reports `tip_down = true` for every
/// report (capacitive monitors without a tip bit only send reports while
/// touched). None on ID mismatch, missing axes, or a short report.
pub fn decode_digitizer_report(layout: &DigitizerReport, report: &[u8]) -> Option<DigitizerSample> {
    if !layout.is_usable() {
        return None;
    }
    let payload = if layout.report_id != 0 {
        if report.first().copied() != Some(layout.report_id) {
            return None;
        }
        &report[1..]
    } else {
        report
    };
    let x = extract_field(payload, &layout.x?)?;
    let y = extract_field(payload, &layout.y?)?;
    let tip_down = match &layout.tip_switch {
        Some(t) => extract_field(payload, t).unwrap_or(0) != 0,
        None => true,
    };
    Some(DigitizerSample { x, y, tip_down })
}

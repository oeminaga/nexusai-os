//! Host tests for `src/drivers/usb_gadget_desc.rs` (2026-11-16, USB MTP board
//! transport plan 3 Task 3): the descriptors a PC sees and the EP0 decoder.
//! A wrong byte here is a PC that never binds its MTP driver, so every
//! constant is pinned.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/drivers/usb_gadget_desc.rs"]
mod usb_gadget_desc;

use usb_gadget_desc::*;

const ID: Identity<'static> = Identity {
    serial: "0123456789ABCDEF",
};

fn setup(rt: u8, r: u8, value: u16, index: u16, length: u16) -> Setup {
    Setup {
        request_type: rt,
        request: r,
        value,
        index,
        length,
    }
}
fn get_desc(ty: u8, idx: u8, len: u16) -> Setup {
    setup(0x80, 6, (u16::from(ty) << 8) | u16::from(idx), 0, len)
}

#[test]
fn device_descriptor_bytes() {
    // MTP: unchanged since plan 3 (bcdDevice 1.00).
    assert_eq!(
        device(&ID, Function::Mtp),
        [18, 1, 0x00, 0x02, 0, 0, 0, 64, 0x09, 0x12, 0x01, 0x00, 0x00, 0x01, 1, 2, 3, 1]
    );
    // Mass storage: same VID/PID/serial, bcdDevice 2.00, so a Windows PC
    // that bound the MTP identity (WPD + cached MS OS 0xEE answer) sees a
    // different device and enumerates the class 08/06/50 function afresh.
    assert_eq!(
        device(&ID, Function::Msc),
        [18, 1, 0x00, 0x02, 0, 0, 0, 64, 0x09, 0x12, 0x01, 0x00, 0x00, 0x02, 1, 2, 3, 1]
    );
}

#[test]
fn get_descriptor_device_follows_the_function() {
    for f in [Function::Mtp, Function::Msc] {
        match decide(&get_desc(1, 0, 255), Speed::High, &ID, false, f) {
            Ep0::In(v) => assert_eq!(v, device(&ID, f).to_vec()),
            _ => panic!("device descriptor not served"),
        }
    }
    match decide(&get_desc(1, 0, 255), Speed::High, &ID, false, Function::Msc) {
        Ep0::In(v) => assert_eq!(&v[12..14], &[0x00, 0x02]),
        _ => panic!("device descriptor not served"),
    }
}

#[test]
fn config_hs_and_fs_packet_sizes() {
    let hs = config(Speed::High, false, Function::Mtp);
    let fs = config(Speed::Full, false, Function::Mtp);
    assert_eq!(hs.len(), 39);
    assert_eq!(&hs[..9], &[9, 2, 39, 0, 1, 1, 0, 0xC0, 0]);
    assert_eq!(&hs[9..18], &[9, 4, 0, 0, 3, 6, 1, 1, 4]);
    assert_eq!(&hs[18..25], &[7, 5, 0x01, 2, 0x00, 0x02, 0]);
    assert_eq!(&hs[25..32], &[7, 5, 0x81, 2, 0x00, 0x02, 0]);
    assert_eq!(&hs[32..39], &[7, 5, 0x82, 3, 64, 0, 6]);
    assert_eq!(&fs[22..24], &[64, 0]);
    assert_eq!(&fs[29..31], &[64, 0]);
    assert_eq!(&fs[36..38], &[64, 0]);
}

#[test]
fn other_speed_config_swaps() {
    let o = config(Speed::High, true, Function::Mtp);
    assert_eq!(o[1], 7);
    assert_eq!(&o[22..24], &[64, 0]);
    let o = config(Speed::Full, true, Function::Mtp);
    assert_eq!(o[1], 7);
    assert_eq!(&o[22..24], &[0x00, 0x02]);
    assert_eq!(&o[29..31], &[0x00, 0x02]);
}

#[test]
fn qualifier_bytes() {
    assert_eq!(qualifier(), [10, 6, 0x00, 0x02, 0, 0, 0, 64, 1, 0]);
}

#[test]
fn string_utf16_and_langid() {
    assert_eq!(string(0, &ID).unwrap(), [4, 3, 0x09, 0x04]);
    assert_eq!(
        string(1, &ID).unwrap(),
        [16, 3, b'N', 0, b'e', 0, b'x', 0, b'u', 0, b's', 0, b'A', 0, b'I', 0]
    );
    let p = string(2, &ID).unwrap();
    assert_eq!(p.len(), 2 + 2 * 18);
    assert_eq!(p[0] as usize, p.len());
    assert_eq!(string(3, &ID).unwrap().len(), 2 + 32);
    assert_eq!(string(4, &ID).unwrap(), [8, 3, b'M', 0, b'T', 0, b'P', 0]);
    assert!(string(5, &ID).is_none());
}

#[test]
fn msft100_string_and_compat_id() {
    let s = string(0xEE, &ID).unwrap();
    assert_eq!(s.len(), 18);
    assert_eq!(&s[..2], &[0x12, 3]);
    assert_eq!(&s[2..16], b"M\0S\0F\0T\01\00\00\0");
    assert_eq!(&s[16..], &[0x01, 0x00]);
    let c = ms_compat_id();
    let mut want = [0u8; 40];
    want[0] = 40;
    want[4] = 0x00;
    want[5] = 0x01;
    want[6] = 0x04;
    want[8] = 1;
    want[16] = 0; // bFirstInterfaceNumber
    want[18..21].copy_from_slice(b"MTP");
    assert_eq!(c, want);
    assert_eq!(&c[18..26], b"MTP\0\0\0\0\0");
}

#[test]
fn vendor_request_returns_compat_id() {
    for rt in [0xC0u8, 0xC1] {
        match decide(
            &setup(rt, 1, 0, 4, 255),
            Speed::High,
            &ID,
            false,
            Function::Mtp,
        ) {
            Ep0::In(v) => assert_eq!(v, ms_compat_id().to_vec()),
            _ => panic!(),
        }
    }
}

#[test]
fn truncates_to_wlength() {
    match decide(&get_desc(1, 0, 8), Speed::High, &ID, false, Function::Mtp) {
        Ep0::In(v) => assert_eq!(v, device(&ID, Function::Mtp)[..8].to_vec()),
        _ => panic!(),
    }
    match decide(&get_desc(1, 0, 255), Speed::High, &ID, false, Function::Mtp) {
        Ep0::In(v) => assert_eq!(v.len(), 18),
        _ => panic!(),
    }
}

#[test]
fn get_descriptor_unknown_index_stalls() {
    assert!(matches!(
        decide(&get_desc(3, 9, 255), Speed::High, &ID, false, Function::Mtp),
        Ep0::Stall
    ));
    assert!(matches!(
        decide(&get_desc(2, 1, 255), Speed::High, &ID, false, Function::Mtp),
        Ep0::Stall
    ));
    assert!(matches!(
        decide(
            &get_desc(0x22, 0, 255),
            Speed::High,
            &ID,
            false,
            Function::Mtp
        ),
        Ep0::Stall
    ));
    assert!(matches!(
        decide(
            &get_desc(3, 0xEE, 255),
            Speed::High,
            &ID,
            false,
            Function::Mtp
        ),
        Ep0::In(_)
    ));
    assert!(matches!(
        decide(&get_desc(6, 0, 255), Speed::High, &ID, false, Function::Mtp),
        Ep0::In(_)
    ));
    assert!(matches!(
        decide(&get_desc(7, 0, 255), Speed::High, &ID, false, Function::Mtp),
        Ep0::In(_)
    ));
}

#[test]
fn class_requests_map() {
    let d = |rt, r| {
        decide(
            &setup(rt, r, 0, 0, 4),
            Speed::High,
            &ID,
            true,
            Function::Mtp,
        )
    };
    assert!(matches!(d(0x21, 0x64), Ep0::MtpCancel));
    assert!(matches!(d(0x21, 0x66), Ep0::MtpReset));
    assert!(matches!(d(0xA1, 0x67), Ep0::MtpStatus));
    assert!(matches!(d(0xA1, 0x65), Ep0::Stall));
    assert!(matches!(d(0x21, 0x67), Ep0::Stall));
}

#[test]
fn vendor_wrong_windex_stalls() {
    assert!(matches!(
        decide(
            &setup(0xC0, 1, 0, 5, 40),
            Speed::High,
            &ID,
            false,
            Function::Mtp
        ),
        Ep0::Stall
    ));
    assert!(matches!(
        decide(
            &setup(0xC0, 2, 0, 4, 40),
            Speed::High,
            &ID,
            false,
            Function::Mtp
        ),
        Ep0::Stall
    ));
}

#[test]
fn standard_requests() {
    let d = |s: Setup, c| decide(&s, Speed::High, &ID, c, Function::Mtp);
    assert!(matches!(
        d(setup(0, 5, 0x1FF, 0, 0), false),
        Ep0::SetAddress(0x7F)
    ));
    assert!(matches!(d(setup(0, 9, 1, 0, 0), false), Ep0::SetConfig(1)));
    assert!(matches!(d(setup(0, 9, 0, 0, 0), true), Ep0::SetConfig(0)));
    assert!(matches!(d(setup(0, 9, 2, 0, 0), false), Ep0::Stall));
    assert!(matches!(d(setup(0x80, 0, 0, 0, 2), false), Ep0::In(v) if v == [1, 0]));
    assert!(matches!(d(setup(0x80, 8, 0, 0, 1), false), Ep0::In(v) if v == [0]));
    assert!(matches!(d(setup(0x80, 8, 0, 0, 1), true), Ep0::In(v) if v == [1]));
    assert!(matches!(
        d(setup(0x02, 1, 0, 0x81, 0), true),
        Ep0::ClearHalt(0x81)
    ));
    assert!(matches!(d(setup(0x02, 1, 1, 0x81, 0), true), Ep0::Stall));
    assert!(matches!(d(setup(0x81, 10, 0, 0, 1), false), Ep0::Stall));
    assert!(matches!(d(setup(0x81, 10, 0, 0, 1), true), Ep0::In(v) if v == [0]));
    assert!(matches!(d(setup(0x01, 11, 0, 0, 0), true), Ep0::Status));
    assert!(matches!(d(setup(0x01, 11, 1, 0, 0), true), Ep0::Stall));
    assert!(matches!(d(setup(0x01, 11, 0, 0, 0), false), Ep0::Stall));
}

#[test]
fn parse_setup_little_endian() {
    let s = parse_setup(&[0x80, 6, 0x00, 0x01, 0x09, 0x04, 0x12, 0x00]);
    assert_eq!(
        (s.request_type, s.request, s.value, s.index, s.length),
        (0x80, 6, 0x0100, 0x0409, 18)
    );
}

fn dm(rt: u8, r: u8, idx: u16, len: u16, conf: bool) -> Ep0 {
    decide(
        &setup(rt, r, 0, idx, len),
        Speed::High,
        &ID,
        conf,
        Function::Msc,
    )
}

#[test]
fn msc_config_is_one_interface_two_bulk_endpoints() {
    let hs = config(Speed::High, false, Function::Msc);
    assert_eq!(hs.len(), 32);
    assert_eq!(&hs[..9], &[9, 2, 32, 0, 1, 1, 0, 0xC0, 0]);
    // Interface 0: 2 endpoints, mass storage / SCSI transparent / BOT.
    assert_eq!(&hs[9..18], &[9, 4, 0, 0, 2, 0x08, 0x06, 0x50, 0]);
    assert_eq!(&hs[18..25], &[7, 5, EP_OUT, 2, 0x00, 0x02, 0]);
    assert_eq!(&hs[25..32], &[7, 5, EP_IN, 2, 0x00, 0x02, 0]);
    let fs = config(Speed::Full, false, Function::Msc);
    assert_eq!(&fs[22..24], &[64, 0]);
    assert_eq!(&fs[29..31], &[64, 0]);
    let o = config(Speed::High, true, Function::Msc);
    assert_eq!(o.len(), 32);
    assert_eq!(&o[..4], &[9, 7, 32, 0]);
    assert_eq!(&o[22..24], &[64, 0]);
    assert_eq!(&o[29..31], &[64, 0]);
    // Via GET_DESCRIPTOR too.
    match decide(&get_desc(2, 0, 255), Speed::High, &ID, false, Function::Msc) {
        Ep0::In(v) => assert_eq!(v, hs),
        _ => panic!(),
    }
}

#[test]
fn msc_class_requests() {
    assert!(matches!(dm(0x21, 0xFF, 0, 0, true), Ep0::MscReset));
    assert!(matches!(dm(0xA1, 0xFE, 0, 1, true), Ep0::In(v) if v == [0]));
    // Truncated to wLength.
    assert!(matches!(dm(0xA1, 0xFE, 0, 0, true), Ep0::In(v) if v.is_empty()));
    // MTP class requests are not MSC requests.
    assert!(matches!(dm(0x21, 0x64, 0, 0, true), Ep0::Stall));
    assert!(matches!(dm(0x21, 0x66, 0, 0, true), Ep0::Stall));
    assert!(matches!(dm(0xA1, 0x67, 0, 4, true), Ep0::Stall));
    // And MSC class requests STALL under MTP.
    let m = |rt, r| {
        decide(
            &setup(rt, r, 0, 0, 1),
            Speed::High,
            &ID,
            true,
            Function::Mtp,
        )
    };
    assert!(matches!(m(0x21, 0xFF), Ep0::Stall));
    assert!(matches!(m(0xA1, 0xFE), Ep0::Stall));
}

#[test]
fn msc_class_requests_check_value_index_and_length() {
    // BOT 1.0 §3.1/§3.2: wValue 0, wIndex = the interface (0); the reset
    // has no data stage.  Anything else is a request error (STALL).
    let req = |rt, r, value, index, length| {
        decide(
            &setup(rt, r, value, index, length),
            Speed::High,
            &ID,
            true,
            Function::Msc,
        )
    };
    assert!(matches!(req(0x21, 0xFF, 1, 0, 0), Ep0::Stall));
    assert!(matches!(req(0x21, 0xFF, 0, 1, 0), Ep0::Stall));
    assert!(matches!(req(0x21, 0xFF, 0, 0, 1), Ep0::Stall));
    assert!(matches!(req(0xA1, 0xFE, 1, 0, 1), Ep0::Stall));
    assert!(matches!(req(0xA1, 0xFE, 0, 1, 1), Ep0::Stall));
    assert!(matches!(req(0x21, 0xFF, 0, 0, 0), Ep0::MscReset));
    assert!(matches!(req(0xA1, 0xFE, 0, 0, 1), Ep0::In(v) if v == [0]));
}

#[test]
fn ms_os_descriptors_only_for_mtp() {
    assert!(matches!(
        decide(
            &get_desc(3, 0xEE, 255),
            Speed::High,
            &ID,
            false,
            Function::Msc
        ),
        Ep0::Stall
    ));
    assert!(matches!(dm(0xC0, 1, 4, 40, false), Ep0::Stall));
    assert!(matches!(dm(0xC1, 1, 4, 40, false), Ep0::Stall));
    // Standard descriptors still served under Msc.
    assert!(matches!(
        decide(&get_desc(1, 0, 18), Speed::High, &ID, false, Function::Msc),
        Ep0::In(_)
    ));
}

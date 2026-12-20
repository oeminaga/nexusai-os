//! Realtek patch container and download conversation; USB recognition and
//! stream reassembly.

use nxbt::rtl::{self, Loader, RtlError, Step};
use nxbt::usb;

/// An "RTBTCore" file: one snippet section with three parts (two for ROM
/// version 0, priorities 5 and 2; one for ROM version 1), one security
/// section with a part for key 7.
fn v2() -> Vec<u8> {
    let mut f = b"RTBTCore".to_vec();
    f.extend([1, 2, 3, 4, 0, 0, 0, 0]);
    f.extend(2u32.to_le_bytes());
    let sub = |eco: u8, prio: u8, key: u8, data: &[u8]| {
        let mut s = vec![eco, prio, key, 0];
        s.extend((data.len() as u32).to_le_bytes());
        s.extend(data);
        s
    };
    let mut sec1 = vec![3, 0, 0, 0];
    sec1.extend(sub(1, 5, 0, &[0xAA; 300]));
    sec1.extend(sub(2, 1, 0, &[0xEE; 40]));
    sec1.extend(sub(1, 2, 0, &[0xBB; 10]));
    f.extend(1u32.to_le_bytes());
    f.extend((sec1.len() as u32).to_le_bytes());
    f.extend(&sec1);
    let mut sec3 = vec![1, 0, 0, 0];
    sec3.extend(sub(1, 1, 7, &[0xCC; 6]));
    f.extend(3u32.to_le_bytes());
    f.extend((sec3.len() as u32).to_le_bytes());
    f.extend(&sec3);
    f.extend([20, 1, 0, 0x51, 0x04, 0xFD, 0x77]);
    f
}

fn all(p: &rtl::Patch) -> Vec<u8> {
    let mut v = vec![0u8; p.len()];
    p.read(0, &mut v);
    v
}

#[test]
fn v2_parts_by_rom_key_and_priority() {
    let f = v2();
    let p = rtl::parse(&f, 0, 0).unwrap();
    let mut want = vec![0xBB; 10];
    want.extend([0xAA; 300]);
    assert_eq!(all(&p), want);
    // A chip with key 7 also gets the security part, lowest priority first.
    let p = rtl::parse(&f, 0, 7).unwrap();
    assert_eq!(all(&p)[..6], [0xCC; 6]);
    assert_eq!(p.len(), 316);
    assert_eq!(all(&rtl::parse(&f, 1, 0).unwrap()), vec![0xEE; 40]);
    assert_eq!(rtl::parse(&f, 2, 0).unwrap_err(), RtlError::NoPatchForRom);
    // A read that starts inside a part and crosses into the next.
    let p = rtl::parse(&f, 0, 0).unwrap();
    let mut b = [0u8; 4];
    p.read(8, &mut b);
    assert_eq!(b, [0xBB, 0xBB, 0xAA, 0xAA]);
}

#[test]
fn refusals() {
    let f = v2();
    assert_eq!(
        rtl::parse(b"not a patch at all......", 0, 0).unwrap_err(),
        RtlError::NotAPatch
    );
    let mut g = f.clone();
    let n = g.len();
    g[n - 7] = 21; // another chip's project
    assert_eq!(rtl::parse(&g, 0, 0).unwrap_err(), RtlError::WrongProject);
    g[n - 1] = 0; // no signature
    assert_eq!(rtl::parse(&g, 0, 0).unwrap_err(), RtlError::WrongProject);
    // Every truncation is an error, never a panic.
    for cut in 0..f.len() {
        let mut t = f[..cut].to_vec();
        t.extend([20, 1, 0, 0x51, 0x04, 0xFD, 0x77]);
        let _ = rtl::parse(&t, 0, 0);
    }
    let mut g = f.clone();
    g[28..32].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes()); // a part length
    assert_eq!(rtl::parse(&g, 0, 0).unwrap_err(), RtlError::Truncated);
}

#[test]
fn v1_patch_ends_with_the_version() {
    let mut f = b"Realtech".to_vec();
    f.extend(0x1122_3344u32.to_le_bytes());
    f.extend(2u16.to_le_bytes());
    f.extend([1, 0, 2, 0]); // chip ids
    f.extend([8, 0, 12, 0]); // lengths
    f.extend(30u32.to_le_bytes());
    f.extend(38u32.to_le_bytes());
    assert_eq!(f.len(), 30);
    f.extend([1; 8]);
    f.extend([2; 12]);
    f.extend([20, 1, 0, 0x51, 0x04, 0xFD, 0x77]);
    let p = rtl::parse(&f, 1, 0).unwrap();
    assert_eq!(all(&p), [2, 2, 2, 2, 2, 2, 2, 2, 0x44, 0x33, 0x22, 0x11]);
}

/// Plays the controller for the loader.
fn run(fw: &[u8], patched_at_first: bool, len_hint: usize) -> (Step, Vec<u8>, Vec<u8>) {
    let (step, got, idx, _) = run_key(fw, patched_at_first, len_hint, 0);
    (step, got, idx)
}

/// `key_refusals`: how many key-id reads the controller refuses (0, 1 = the
/// current command only, 2 = both).  Also returns how the key was read.
fn run_key(
    fw: &[u8],
    patched_at_first: bool,
    len_hint: usize,
    key_refusals: u8,
) -> (Step, Vec<u8>, Vec<u8>, rtl::KeyRead) {
    let mut l = Loader::new(fw);
    let mut order: Vec<u16> = Vec::new();
    let mut buf: rtl::CmdBuf = [0; 256];
    let mut step = l.start(&mut buf);
    let mut patched = patched_at_first;
    let mut got = Vec::new();
    let mut idx = Vec::new();
    for _ in 0..(len_hint / 252 + 20) {
        let n = match step {
            Step::Send(n) => n,
            Step::SendThenWait(n) => {
                assert_eq!(&buf[..n], [0x66, 0xFC, 0]);
                patched = false;
                step = l.resume(&mut buf);
                continue;
            }
            s => {
                // The order Linux sends: sub-version, version, ROM, key.
                let head: Vec<u16> = order
                    .iter()
                    .copied()
                    .filter(|&o| o != rtl::OP_DOWNLOAD)
                    .collect();
                let want = [
                    rtl::OP_READ_REG16,
                    rtl::OP_READ_LOCAL_VERSION,
                    rtl::OP_READ_ROM_VERSION,
                    rtl::OP_READ_REG16,
                ];
                assert!(head.windows(4).any(|w| w == want), "{head:04x?}");
                assert_eq!(head[0], rtl::OP_READ_REG16);
                assert_eq!(*head.last().unwrap(), rtl::OP_READ_LOCAL_VERSION);
                return (s, got, idx, l.key_read);
            }
        };
        let opcode = u16::from_le_bytes([buf[0], buf[1]]);
        order.push(opcode);
        assert_eq!(buf[2] as usize, n - 3);
        let ret: Vec<u8> = match opcode {
            rtl::OP_READ_LOCAL_VERSION if patched => {
                vec![0, 0x0B, 0x99, 0x99, 0x0B, 0x5D, 0, 0x77, 0x77]
            }
            rtl::OP_READ_LOCAL_VERSION => vec![0, 0x0B, 0x0B, 0x00, 0x0B, 0x5D, 0, 0x52, 0x88],
            rtl::OP_READ_ROM_VERSION => vec![0, 0],
            rtl::OP_READ_REG16 if buf[3..n] == rtl::CHIP_SUBVER => vec![0, 0x52, 0x88],
            rtl::OP_READ_REG16 if buf[3..n] == rtl::SEC_PROJ => {
                assert_eq!(&buf[..n], [0x61, 0xFC, 5, 0x10, 0xA4, 0xAD, 0x00, 0xB0]);
                if key_refusals >= 1 {
                    vec![0x01]
                } else {
                    vec![0, 0, 0]
                }
            }
            rtl::OP_READ_REG16 => {
                assert_eq!(&buf[3..n], rtl::SEC_PROJ_OLD);
                if key_refusals >= 2 {
                    vec![0x01]
                } else {
                    vec![0, 0, 0]
                }
            }
            rtl::OP_DOWNLOAD => {
                idx.push(buf[3]);
                got.extend(&buf[4..n]);
                if buf[3] & 0x80 != 0 {
                    patched = true;
                }
                vec![0, buf[3]]
            }
            _ => panic!("unexpected opcode {opcode:04x}"),
        };
        step = l.on_complete(opcode, &ret, &mut buf);
    }
    panic!("the download never ended");
}

#[test]
fn download_conversation_and_fragment_numbers() {
    let f = v2();
    let (step, got, idx) = run(&f, false, 310);
    assert_eq!(step, Step::Done);
    assert_eq!(got.len(), 310);
    assert_eq!(idx, [0, 0x81]);
    // A controller that kept a patch over a reboot is asked to drop it.
    let (step, got, _) = run(&f, true, 310);
    assert_eq!((step, got.len()), (Step::Done, 310));

    // A large patch: the index runs 0..=0x7F, then 1..=0x7F again.
    let mut big = b"RTBTCore".to_vec();
    big.extend([0; 8]);
    big.extend(1u32.to_le_bytes());
    let n = 252 * 300;
    big.extend(1u32.to_le_bytes());
    big.extend((12 + n as u32).to_le_bytes());
    big.extend([1, 0, 0, 0, 1, 0, 0, 0]);
    big.extend((n as u32).to_le_bytes());
    big.extend((0..n).map(|i| (i % 253) as u8));
    big.extend([20, 1, 0, 0x51, 0x04, 0xFD, 0x77]);
    let (step, got, idx) = run(&big, false, n);
    assert_eq!(step, Step::Done);
    assert!(got.iter().enumerate().all(|(i, &b)| b == (i % 253) as u8));
    assert_eq!(got.len(), n);
    assert_eq!(idx.len(), 301);
    assert_eq!(&idx[126..130], [0x7E, 0x7F, 1, 2]);
    assert_eq!(idx[254], 0x7F);
    assert_eq!(idx[255], 1);
    // A multiple of the fragment size ends with an empty last fragment.
    assert_eq!(*idx.last().unwrap() & 0x80, 0x80);
}

/// The key-id read: the current command, the older one when the chip
/// refuses it, and a download either way (the file has no key-bound part).
#[test]
fn key_id_read_falls_back() {
    let f = v2();
    for (refusals, want) in [
        (0, rtl::KeyRead::New),
        (1, rtl::KeyRead::Old),
        (2, rtl::KeyRead::Refused),
    ] {
        let (step, got, _, how) = run_key(&f, false, 310, refusals);
        assert_eq!((step, got.len(), how), (Step::Done, 310, want));
    }
}

#[test]
fn real_firmware_when_given() {
    // RTL_BT_FW=<path to linux-firmware rtl_bt/rtl8852bu_fw.bin>
    let Ok(path) = std::env::var("RTL_BT_FW") else {
        return;
    };
    let f = std::fs::read(path).unwrap();
    let mut seen = 0;
    for rom in 0..4u8 {
        if let Ok(p) = rtl::parse(&f, rom, 0) {
            seen += 1;
            assert!(
                p.len() > 10_000 && p.len() < f.len(),
                "rom {rom}: {}",
                p.len()
            );
            println!("rom {rom}: {} bytes, {} fragments", p.len(), p.fragments());
        }
    }
    assert!(seen >= 1);
}

#[test]
fn usb_function_and_streams() {
    // Configuration: interface 0 alt 0 (E0/01/01) with interrupt IN 0x81,
    // bulk OUT 0x02, bulk IN 0x82; then interface 1 (isochronous, ignored).
    let cfg = [
        9, 2, 46, 0, 2, 1, 0, 0xE0, 50, //
        9, 4, 0, 0, 3, 0xE0, 1, 1, 0, //
        7, 5, 0x81, 3, 16, 0, 1, //
        7, 5, 0x02, 2, 64, 0, 0, //
        7, 5, 0x82, 2, 64, 0, 0, //
        9, 4, 1, 0, 0, 0xE0, 1, 1, 0,
    ];
    let e = usb::find(&cfg).unwrap();
    assert_eq!(
        (
            e.iface,
            e.evt_in,
            e.evt_mps,
            e.acl_in,
            e.acl_out,
            e.acl_out_mps
        ),
        (0, 0x81, 16, 0x82, 0x02, 64)
    );
    for cut in 0..cfg.len() {
        let _ = usb::find(&cfg[..cut]);
    }
    let mut hid = cfg;
    hid[14] = 3;
    assert!(usb::find(&hid).is_none());

    let mut a = usb::Asm::events();
    let mut ev = vec![0x0E, 30];
    ev.extend(0..30u8);
    assert!(a.push(&ev[..16]).is_none());
    assert_eq!(a.push(&ev[16..]).unwrap(), &ev[..]);
    // An event that fills its last transfer exactly still completes.
    let ev2 = [0x0F, 14, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13];
    assert_eq!(a.push(&ev2).unwrap(), &ev2);
    // Bytes past the end drop the stream; the next packet is read again.
    assert!(a.push(&[0x0E, 1, 0, 0]).is_none());
    assert_eq!(a.dropped, 1);
    assert_eq!(a.push(&[0x0E, 1, 0]).unwrap(), &[0x0E, 1, 0]);

    let mut d = usb::Asm::data();
    let mut acl = vec![0x40, 0x20, 100, 0];
    acl.extend(0..100u8);
    assert!(d.push(&acl[..64]).is_none());
    assert_eq!(d.push(&acl[64..]).unwrap(), &acl[..]);
    assert!(d.push(&[0x40, 0x20, 0xFF, 0xFF]).is_none());
    assert_eq!(d.dropped, 1);
}

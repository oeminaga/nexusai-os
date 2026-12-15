//! Host tests for `src/kernel/msc_scsi.rs` (2026-11-21, USB read-only drive
//! plan Task 3).  A wrong byte in these structures is a drive the host OS
//! will not mount (or mounts read-write and then corrupts), so every offset
//! is pinned against USB MSC BOT 1.0 / SPC-4 / SBC-3 / UFI.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/msc_scsi.rs"]
mod msc_scsi;

use msc_scsi::*;

fn cbw_bytes(cb: &[u8], data_len: u32, dir_in: bool) -> Vec<u8> {
    let mut p = vec![0u8; 31];
    p[0..4].copy_from_slice(&0x4342_5355u32.to_le_bytes());
    p[4..8].copy_from_slice(&0xA1B2_C3D4u32.to_le_bytes());
    p[8..12].copy_from_slice(&data_len.to_le_bytes());
    p[12] = if dir_in { 0x80 } else { 0 };
    p[14] = cb.len() as u8;
    p[15..15 + cb.len()].copy_from_slice(cb);
    p
}

fn cbw(cb: &[u8], data_len: u32) -> Cbw {
    parse_cbw(&cbw_bytes(cb, data_len, true)).unwrap()
}

fn ready(sectors: u64) -> Target {
    let mut t = Target::new();
    t.set_medium(Medium::Ready { sectors, serial: 1 });
    // consume the arm-on-insert unit attention
    let _ = t.command(&cbw(&[0x00; 6], 0));
    t
}

fn data(a: Action) -> Vec<u8> {
    match a {
        Action::DataIn(v) => v,
        other => panic!("expected DataIn, got {other:?}"),
    }
}

#[test]
fn cbw_parse_rejects_bad_signature_length_and_lun() {
    let good = cbw_bytes(&[0x12, 0, 0, 0, 36, 0], 36, true);
    let c = parse_cbw(&good).unwrap();
    assert_eq!(c.tag, 0xA1B2_C3D4);
    assert_eq!(c.data_len, 36);
    assert!(c.dir_in);
    assert_eq!(c.lun, 0);
    assert_eq!(c.cb_len, 6);
    assert_eq!(c.cb[0], 0x12);
    assert!(!parse_cbw(&cbw_bytes(&[0x12], 0, false)).unwrap().dir_in);

    assert!(parse_cbw(&good[..30]).is_none());
    let mut long = good.clone();
    long.push(0);
    assert!(parse_cbw(&long).is_none());
    let mut bad = good.clone();
    bad[0] ^= 1;
    assert!(parse_cbw(&bad).is_none());
    let mut z = good.clone();
    z[14] = 0;
    assert!(parse_cbw(&z).is_none());
    let mut big = good.clone();
    big[14] = 17;
    assert!(parse_cbw(&big).is_none());
    let mut l = good.clone();
    l[13] = 1;
    assert!(parse_cbw(&l).is_none());
    // reserved high bits of cb_len / lun bytes are ignored, not a reason to refuse
    let mut ok = good.clone();
    ok[14] = 0x20 | 6;
    assert_eq!(parse_cbw(&ok).unwrap().cb_len, 6);

    let s = csw(0x1122_3344, 5, 1);
    assert_eq!(&s[0..4], &[0x55, 0x53, 0x42, 0x53]);
    assert_eq!(&s[4..8], &0x1122_3344u32.to_le_bytes());
    assert_eq!(&s[8..12], &5u32.to_le_bytes());
    assert_eq!(s[12], 1);
}

#[test]
fn inquiry_reports_removable_nexusai_recordings() {
    let mut t = Target::new();
    let d = data(t.command(&cbw(&[0x12, 0, 0, 0, 36, 0], 36)));
    assert_eq!(d.len(), 36);
    assert_eq!(d[0], 0x00);
    assert_eq!(d[1], 0x80);
    assert_eq!(d[2], 0x06);
    assert_eq!(d[3], 0x02);
    assert_eq!(d[4], 31);
    assert_eq!(&d[8..16], b"NexusAI ");
    assert_eq!(&d[16..32], b"Recordings      ");
    assert_eq!(&d[32..36], b"0001");
    // cut to the host's data_len and to the CDB allocation length
    assert_eq!(data(t.command(&cbw(&[0x12, 0, 0, 0, 36, 0], 5))).len(), 5);
    assert_eq!(data(t.command(&cbw(&[0x12, 0, 0, 0, 8, 0], 36))).len(), 8);
    // EVPD pages are not implemented
    assert_eq!(
        t.command(&cbw(&[0x12, 1, 0x80, 0, 36, 0], 36)),
        Action::Fail(Sense::INVALID_FIELD)
    );
}

#[test]
fn absent_and_preparing_report_not_ready() {
    let mut t = Target::new();
    let tur = cbw(&[0x00; 6], 0);
    assert_eq!(t.command(&tur), Action::Fail(Sense::MEDIUM_ABSENT));
    let d = data(t.command(&cbw(&[0x03, 0, 0, 0, 18, 0], 18)));
    assert_eq!(d.len(), 18);
    assert_eq!(d[0], 0x70);
    assert_eq!(d[2], 0x02);
    assert_eq!(d[7], 10);
    assert_eq!(d[12], 0x3A);
    assert_eq!(d[13], 0x00);
    // sense is consumed by REQUEST SENSE
    assert_eq!(t.last_sense(), Sense::NO_SENSE);

    t.set_medium(Medium::Preparing);
    assert_eq!(t.command(&tur), Action::Fail(Sense::BECOMING_READY));
    assert_eq!(t.last_sense(), Sense::BECOMING_READY);
    let d = data(t.command(&cbw(&[0x03, 0, 0, 0, 18, 0], 18)));
    assert_eq!((d[2], d[12], d[13]), (0x02, 0x04, 0x01));
    // READ CAPACITY and READ also refuse while not ready
    assert_eq!(
        t.command(&cbw(&[0x25; 10], 8)),
        Action::Fail(Sense::BECOMING_READY)
    );
}

#[test]
fn ready_after_change_reports_medium_changed_once() {
    let mut t = Target::new();
    t.set_medium(Medium::Ready {
        sectors: 100,
        serial: 7,
    });
    let tur = cbw(&[0x00; 6], 0);
    assert_eq!(t.command(&tur), Action::Fail(Sense::MEDIUM_CHANGED));
    assert_eq!(t.command(&tur), Action::NoData);
    // same serial again: no new attention
    t.set_medium(Medium::Ready {
        sectors: 100,
        serial: 7,
    });
    assert_eq!(t.command(&tur), Action::NoData);
    // different serial: armed again
    t.set_medium(Medium::Ready {
        sectors: 100,
        serial: 8,
    });
    assert_eq!(t.command(&tur), Action::Fail(Sense::MEDIUM_CHANGED));
    assert_eq!(t.command(&tur), Action::NoData);
    // INQUIRY does not consume it
    t.set_medium(Medium::Ready {
        sectors: 100,
        serial: 9,
    });
    let _ = t.command(&cbw(&[0x12, 0, 0, 0, 36, 0], 36));
    assert_eq!(t.command(&tur), Action::Fail(Sense::MEDIUM_CHANGED));
}

#[test]
fn read_capacity_10_and_16() {
    let mut t = ready(0x1000);
    let d = data(t.command(&cbw(&[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], 8)));
    assert_eq!(d, [0, 0, 0x0F, 0xFF, 0, 0, 2, 0]);

    let big = 0x2_0000_0000u64;
    let mut t = ready(big);
    let d = data(t.command(&cbw(&[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], 8)));
    assert_eq!(d, [0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 2, 0]);
    let mut cb = [0u8; 16];
    cb[0] = 0x9E;
    cb[1] = 0x10;
    cb[13] = 32;
    let d = data(t.command(&cbw(&cb, 32)));
    assert_eq!(d.len(), 32);
    assert_eq!(&d[0..8], &(big - 1).to_be_bytes());
    assert_eq!(&d[8..12], &512u32.to_be_bytes());
    assert!(d[12..].iter().all(|b| *b == 0));
    cb[1] = 0x11;
    assert_eq!(t.command(&cbw(&cb, 32)), Action::Fail(Sense::INVALID_FIELD));
}

#[test]
fn mode_sense_sets_write_protect() {
    let mut t = ready(10);
    // Page 0x3F (all pages): header + the caching page (SBC-3 §6.5.5).
    let d = data(t.command(&cbw(&[0x1A, 0, 0x3F, 0, 192, 0], 192)));
    assert_eq!(d.len(), 4 + 20);
    assert_eq!(d[0], 3 + 20);
    assert_eq!(d[2] & 0x80, 0x80);
    assert_eq!(d[3], 0);
    assert_eq!(&d[4..6], &[0x08, 0x12]);
    let mut cb = [0u8; 10];
    cb[0] = 0x5A;
    cb[2] = 0x3F;
    cb[8] = 192;
    let d = data(t.command(&cbw(&cb, 192)));
    assert_eq!(d.len(), 8 + 20);
    assert_eq!(&d[0..2], &[0, 6 + 20]);
    assert_eq!(d[3] & 0x80, 0x80);
    assert_eq!(&d[6..8], &[0, 0]);
    assert_eq!(&d[8..10], &[0x08, 0x12]);
    // works with no medium too
    let mut a = Target::new();
    assert_eq!(
        data(a.command(&cbw(&[0x1A, 0, 0x3F, 0, 192, 0], 192)))[2] & 0x80,
        0x80
    );
}

#[test]
fn every_write_class_opcode_is_refused() {
    for op in [
        0x0Au8, 0x2A, 0xAA, 0x8A, 0x2E, 0x8E, 0xAE, 0x04, 0x3B, 0x41, 0x93, 0x42, 0x89, 0x3F, 0x7F,
        0x07, 0x15, 0x55,
    ] {
        let mut cb = [0u8; 10];
        cb[0] = op;
        cb[8] = 1;
        // Refusal must hold with a ready medium and with none at all.
        for mut t in [ready(100), Target::new()] {
            assert_eq!(
                t.command(&cbw(&cb, 512)),
                Action::Fail(Sense::WRITE_PROTECTED),
                "opcode {op:#04x}"
            );
            assert_eq!(t.last_sense(), Sense::WRITE_PROTECTED);
        }
    }
}

#[test]
fn read_10_and_16_map_to_read_action() {
    let mut t = ready(100);
    let mut cb = [0u8; 10];
    cb[0] = 0x28;
    cb[2..6].copy_from_slice(&10u32.to_be_bytes());
    cb[7..9].copy_from_slice(&5u16.to_be_bytes());
    assert_eq!(
        t.command(&cbw(&cb, 5 * 512)),
        Action::Read { lba: 10, count: 5 }
    );
    cb[2..6].copy_from_slice(&96u32.to_be_bytes());
    assert_eq!(
        t.command(&cbw(&cb, 5 * 512)),
        Action::Fail(Sense::LBA_OUT_OF_RANGE)
    );
    cb[2..6].copy_from_slice(&95u32.to_be_bytes());
    assert_eq!(
        t.command(&cbw(&cb, 5 * 512)),
        Action::Read { lba: 95, count: 5 }
    );
    cb[7..9].copy_from_slice(&0u16.to_be_bytes());
    assert_eq!(t.command(&cbw(&cb, 0)), Action::NoData);

    let mut c16 = [0u8; 16];
    c16[0] = 0x88;
    c16[2..10].copy_from_slice(&40u64.to_be_bytes());
    c16[10..14].copy_from_slice(&60u32.to_be_bytes());
    assert_eq!(
        t.command(&cbw(&c16, 60 * 512)),
        Action::Read { lba: 40, count: 60 }
    );
    c16[10..14].copy_from_slice(&61u32.to_be_bytes());
    assert_eq!(
        t.command(&cbw(&c16, 61 * 512)),
        Action::Fail(Sense::LBA_OUT_OF_RANGE)
    );
    // overflow of lba + count must not wrap into range
    c16[2..10].copy_from_slice(&u64::MAX.to_be_bytes());
    c16[10..14].copy_from_slice(&2u32.to_be_bytes());
    assert_eq!(
        t.command(&cbw(&c16, 1024)),
        Action::Fail(Sense::LBA_OUT_OF_RANGE)
    );
}

#[test]
fn read_format_capacities_one_formatted_descriptor() {
    let mut t = ready(0x1000);
    let d = data(t.command(&cbw(&[0x23, 0, 0, 0, 0, 0, 0, 0, 252, 0], 252)));
    assert_eq!(d.len(), 12);
    assert_eq!(&d[0..4], &[0, 0, 0, 8]);
    assert_eq!(&d[4..8], &0x1000u32.to_be_bytes());
    assert_eq!(d[8], 0x02);
    assert_eq!(&d[9..12], &[0, 2, 0]);
    // no medium: descriptor type 3 (no cartridge), zero blocks
    let mut a = Target::new();
    let d = data(a.command(&cbw(&[0x23, 0, 0, 0, 0, 0, 0, 0, 252, 0], 252)));
    assert_eq!(&d[4..8], &[0, 0, 0, 0]);
    assert_eq!(d[8], 0x03);
}

#[test]
fn sync_cache_prevent_allow_and_eject() {
    let mut t = ready(100);
    assert_eq!(t.command(&cbw(&[0x35; 10], 0)), Action::NoData);
    assert_eq!(t.command(&cbw(&[0x1E, 0, 0, 0, 1, 0], 0)), Action::NoData);
    assert_eq!(t.command(&cbw(&[0x1B, 0, 0, 0, 0x02, 0], 0)), Action::Eject);
    assert_eq!(
        t.command(&cbw(&[0x1B, 0, 0, 0, 0x03, 0], 0)),
        Action::NoData
    );
    assert_eq!(
        t.command(&cbw(&[0x1B, 0, 0, 0, 0x01, 0], 0)),
        Action::NoData
    );
}

#[test]
fn unknown_opcode_is_invalid() {
    let mut t = ready(100);
    assert_eq!(
        t.command(&cbw(&[0xC5, 0, 0, 0, 0, 0], 0)),
        Action::Fail(Sense::INVALID_OPCODE)
    );
    assert_eq!(t.last_sense(), Sense::INVALID_OPCODE);
}

#[test]
fn set_sense_reaches_the_next_request_sense() {
    // Task 6: the transport reports a READ whose data source ended
    // mid-transfer as MEDIUM NOT PRESENT.
    let mut t = ready(100);
    let _ = t.command(&cbw(&[0x28, 0, 0, 0, 0, 0, 0, 0, 1, 0], 512));
    t.set_sense(Sense::MEDIUM_ABSENT);
    let s = data(t.command(&cbw(&[0x03, 0, 0, 0, 18, 0], 18)));
    assert_eq!((s[2], s[12], s[13]), (0x02, 0x3A, 0x00));
    // Reported once.
    let s = data(t.command(&cbw(&[0x03, 0, 0, 0, 18, 0], 18)));
    assert_eq!((s[2], s[12], s[13]), (0x00, 0x00, 0x00));
}

#[test]
fn mode_sense_honours_page_code_and_control() {
    let mut t = ready(10);
    // Caching page alone (Linux sd asks for it to learn the write cache).
    let d = data(t.command(&cbw(&[0x1A, 0, 0x08, 0, 192, 0], 192)));
    assert_eq!(d.len(), 24);
    assert_eq!(&d[4..6], &[0x08, 0x12]);
    assert_eq!(
        d[6] & 0x05,
        0,
        "WCE=0, RCD=0: no write cache, read cache on"
    );
    // Page 0 (vendor specific, no page format): header only.
    let d = data(t.command(&cbw(&[0x1A, 0, 0x00, 0, 192, 0], 192)));
    assert_eq!(d.len(), 4);
    assert_eq!(d[2] & 0x80, 0x80);
    // An unsupported page is INVALID FIELD IN CDB (SPC-4 §6.11).
    assert_eq!(
        t.command(&cbw(&[0x1A, 0, 0x1C, 0, 192, 0], 192)),
        Action::Fail(Sense::INVALID_FIELD)
    );
    // PC = 3 (saved values): SAVING PARAMETERS NOT SUPPORTED.
    assert_eq!(
        t.command(&cbw(&[0x1A, 0, 0xC0 | 0x3F, 0, 192, 0], 192)),
        Action::Fail(Sense::SAVING_NOT_SUPPORTED)
    );
}

#[test]
fn read_6_and_12_map_to_read_action() {
    let mut t = ready(1000);
    // READ(6): 21-bit LBA, transfer length 0 means 256 blocks (SBC-3 §5.13).
    assert_eq!(
        t.command(&cbw(&[0x08, 0x00, 0x01, 0x02, 4, 0], 2048)),
        Action::Read {
            lba: 0x102,
            count: 4
        }
    );
    assert_eq!(
        t.command(&cbw(&[0x08, 0, 0, 0, 0, 0], 256 * 512)),
        Action::Read { lba: 0, count: 256 }
    );
    assert_eq!(
        t.command(&cbw(&[0x08, 0, 0x03, 0xE7, 2, 0], 1024)),
        Action::Fail(Sense::LBA_OUT_OF_RANGE)
    );
    // READ(12).
    let mut cb = [0u8; 12];
    cb[0] = 0xA8;
    cb[2..6].copy_from_slice(&10u32.to_be_bytes());
    cb[6..10].copy_from_slice(&3u32.to_be_bytes());
    assert_eq!(
        t.command(&cbw(&cb, 1536)),
        Action::Read { lba: 10, count: 3 }
    );
}

#[test]
fn zero_length_read_past_the_end_is_out_of_range() {
    let mut t = ready(100);
    // count 0 at the last LBA: valid, nothing transferred.
    let mut cb = [0u8; 10];
    cb[0] = 0x28;
    cb[2..6].copy_from_slice(&99u32.to_be_bytes());
    assert_eq!(t.command(&cbw(&cb, 0)), Action::NoData);
    // count 0 at LBA == capacity: past the medium (SBC-3).
    cb[2..6].copy_from_slice(&100u32.to_be_bytes());
    assert_eq!(
        t.command(&cbw(&cb, 0)),
        Action::Fail(Sense::LBA_OUT_OF_RANGE)
    );
}

#[test]
fn cdb_shorter_than_its_opcode_group_is_invalid() {
    let mut t = ready(100);
    // READ(10) is a 10-byte CDB; a CBW declaring 6 bytes cannot carry it.
    let mut p = cbw_bytes(&[0x28, 0, 0, 0, 0, 0, 0, 0, 1, 0], 512, true);
    p[14] = 6;
    let c = parse_cbw(&p).unwrap();
    assert_eq!(t.command(&c), Action::Fail(Sense::INVALID_FIELD));
    // Longer than needed is fine (Windows pads to 12 / 16).
    let mut p = cbw_bytes(&[0x00; 12], 0, true);
    p[14] = 12;
    assert_eq!(t.command(&parse_cbw(&p).unwrap()), Action::NoData);
}

#[test]
fn request_sense_reports_a_persisting_not_ready_condition() {
    // SPC-4 §5.12: with no prior error, REQUEST SENSE still reports why the
    // unit is not ready, every time it is asked.
    let mut t = Target::new();
    for _ in 0..2 {
        let d = data(t.command(&cbw(&[0x03, 0, 0, 0, 18, 0], 18)));
        assert_eq!((d[2], d[12], d[13]), (0x02, 0x3A, 0x00));
    }
    t.set_medium(Medium::Preparing);
    let d = data(t.command(&cbw(&[0x03, 0, 0, 0, 18, 0], 18)));
    assert_eq!((d[2], d[12], d[13]), (0x02, 0x04, 0x01));
}

#[test]
fn request_sense_reports_and_clears_a_pending_medium_changed() {
    let mut t = Target::new();
    t.set_medium(Medium::Ready {
        sectors: 100,
        serial: 7,
    });
    let d = data(t.command(&cbw(&[0x03, 0, 0, 0, 18, 0], 18)));
    assert_eq!((d[2], d[12], d[13]), (0x06, 0x28, 0x00));
    // Cleared: the next medium command succeeds.
    assert_eq!(t.command(&cbw(&[0x00; 6], 0)), Action::NoData);
}

#[test]
fn request_sense_descriptor_format_when_asked() {
    let mut t = ready(100);
    let _ = t.command(&cbw(&[0xC5, 0, 0, 0, 0, 0], 0));
    let d = data(t.command(&cbw(&[0x03, 0x01, 0, 0, 252, 0], 252)));
    // SPC-4 §4.5.2: response code 0x72, key/ASC/ASCQ in bytes 1-3.
    assert_eq!(d.len(), 8);
    assert_eq!(&d[0..4], &[0x72, 0x05, 0x20, 0x00]);
    assert_eq!(d[7], 0);
}

#[test]
fn medium_error_sense_for_a_failed_read() {
    assert_eq!(
        (
            Sense::UNRECOVERED_READ.key,
            Sense::UNRECOVERED_READ.asc,
            Sense::UNRECOVERED_READ.ascq
        ),
        (0x03, 0x11, 0x00)
    );
}

//! Host tests for `kernel/dicom_file.rs` (2026-12-12): the Part 10 header
//! the DICOM SCP writes, the stored-object image decoder and Study Root
//! C-FIND matching — plus the DIMSE additions in `kernel/dicom.rs` that go
//! with them.  The REAL modules are mounted; nothing here re-implements them.
//!
//! Every byte fed to these parsers on the device is untrusted (a peer's
//! identifier, a file on the card), so each group ends with a "damaged
//! input never panics" sweep.

extern crate alloc;

#[path = "../src/kernel/dicom.rs"]
mod dicom;
#[path = "../src/kernel/dicom_file.rs"]
mod dicom_file;
#[allow(dead_code)]
#[path = "../src/kernel/jpeg.rs"]
mod jpeg;

use dicom_file::*;

const SC: &str = "1.2.840.10008.5.1.4.1.1.7";
const INST: &str = "1.2.826.0.1.3680043.9.7.1.1";
const STUDY_A: &str = "1.2.826.0.1.3680043.9.7.10";
const STUDY_B: &str = "1.2.826.0.1.3680043.9.7.20";

// ── Builders (Implicit VR Little Endian) ────────────────────────────────────

fn el(out: &mut Vec<u8>, group: u16, elem: u16, value: &[u8]) {
    out.extend_from_slice(&group.to_le_bytes());
    out.extend_from_slice(&elem.to_le_bytes());
    let odd = value.len() & 1;
    out.extend_from_slice(&((value.len() + odd) as u32).to_le_bytes());
    out.extend_from_slice(value);
    if odd == 1 {
        out.push(
            if group == 0x0020 && elem <= 0x000E || elem == 0x0016 || elem == 0x0018 {
                0
            } else {
                b' '
            },
        );
    }
}

fn us(out: &mut Vec<u8>, group: u16, elem: u16, v: u16) {
    el(out, group, elem, &v.to_le_bytes());
}

struct Obj<'a> {
    inst: &'a str,
    study: &'a str,
    series: &'a str,
    patient_id: &'a str,
    patient_name: &'a str,
    date: &'a str,
    modality: &'a str,
    accession: &'a str,
    instance_number: &'a str,
}

impl Default for Obj<'_> {
    fn default() -> Self {
        Obj {
            inst: INST,
            study: STUDY_A,
            series: "1.2.826.0.1.3680043.9.7.10.1",
            patient_id: "MRN-0001",
            patient_name: "DOE^JANE",
            date: "20261201",
            modality: "OT",
            accession: "ACC1",
            instance_number: "1",
        }
    }
}

/// Group 0008..0020 of a Secondary Capture object.
fn head(o: &Obj) -> Vec<u8> {
    let mut d = Vec::new();
    el(&mut d, 0x0008, 0x0005, b"ISO_IR 100");
    el(&mut d, 0x0008, 0x0016, SC.as_bytes());
    el(&mut d, 0x0008, 0x0018, o.inst.as_bytes());
    el(&mut d, 0x0008, 0x0020, o.date.as_bytes());
    el(&mut d, 0x0008, 0x0030, b"101500");
    el(&mut d, 0x0008, 0x0050, o.accession.as_bytes());
    el(&mut d, 0x0008, 0x0060, o.modality.as_bytes());
    el(&mut d, 0x0010, 0x0010, o.patient_name.as_bytes());
    el(&mut d, 0x0010, 0x0020, o.patient_id.as_bytes());
    el(&mut d, 0x0020, 0x000D, o.study.as_bytes());
    el(&mut d, 0x0020, 0x000E, o.series.as_bytes());
    el(&mut d, 0x0020, 0x0010, b"S1");
    el(&mut d, 0x0020, 0x0011, b"2");
    el(&mut d, 0x0020, 0x0013, o.instance_number.as_bytes());
    d
}

struct Img<'a> {
    samples: u16,
    photometric: &'a [u8],
    planar: Option<u16>,
    rows: u16,
    cols: u16,
    alloc: u16,
    stored: u16,
    high: u16,
    repr: u16,
    pixels: &'a [u8],
}

fn image_group(i: &Img) -> Vec<u8> {
    let mut d = Vec::new();
    us(&mut d, 0x0028, 0x0002, i.samples);
    el(&mut d, 0x0028, 0x0004, i.photometric);
    if let Some(p) = i.planar {
        us(&mut d, 0x0028, 0x0006, p);
    }
    us(&mut d, 0x0028, 0x0010, i.rows);
    us(&mut d, 0x0028, 0x0011, i.cols);
    us(&mut d, 0x0028, 0x0100, i.alloc);
    us(&mut d, 0x0028, 0x0101, i.stored);
    us(&mut d, 0x0028, 0x0102, i.high);
    us(&mut d, 0x0028, 0x0103, i.repr);
    el(&mut d, 0x7FE0, 0x0010, i.pixels);
    d
}

fn part10(o: &Obj, i: &Img) -> Vec<u8> {
    let mut f = build_file_meta(SC, o.inst, TS_IMPLICIT_VR_LE).unwrap();
    f.extend_from_slice(&head(o));
    f.extend_from_slice(&image_group(i));
    f
}

fn mono8<'a>(pixels: &'a [u8], rows: u16, cols: u16) -> Img<'a> {
    Img {
        samples: 1,
        photometric: b"MONOCHROME2",
        planar: None,
        rows,
        cols,
        alloc: 8,
        stored: 8,
        high: 7,
        repr: 0,
        pixels,
    }
}

/// Deterministic damage: the same sweep on every run.
fn lcg(state: &mut u32) -> u32 {
    *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    *state >> 8
}

// ── 1. Part 10 header ───────────────────────────────────────────────────────

#[test]
fn file_meta_has_the_ps3_10_layout() {
    let m = build_file_meta(SC, INST, TS_IMPLICIT_VR_LE).unwrap();
    assert!(m.len() <= FILE_META_MAX);
    assert!(
        m[..128].iter().all(|&b| b == 0),
        "preamble is 128 zero bytes"
    );
    assert_eq!(&m[128..132], b"DICM");
    // (0002,0000) UL, length 4: the bytes that follow it.
    assert_eq!(
        &m[132..140],
        &[0x02, 0x00, 0x00, 0x00, b'U', b'L', 0x04, 0x00]
    );
    let group_len = u32::from_le_bytes([m[140], m[141], m[142], m[143]]) as usize;
    assert_eq!(
        group_len,
        m.len() - 144,
        "group length covers the rest of group 0002"
    );
    // (0002,0001) OB 00\01 in the long form.
    assert_eq!(
        &m[144..158],
        &[0x02, 0x00, 0x01, 0x00, b'O', b'B', 0, 0, 2, 0, 0, 0, 0x00, 0x01]
    );
    // The remaining elements in order, each Explicit VR with an even length.
    let mut pos = 158;
    let mut seen = Vec::new();
    while pos < m.len() {
        assert_eq!(&m[pos..pos + 2], &[0x02, 0x00]);
        let elem = u16::from_le_bytes([m[pos + 2], m[pos + 3]]);
        let vr = [m[pos + 4], m[pos + 5]];
        let len = u16::from_le_bytes([m[pos + 6], m[pos + 7]]) as usize;
        assert_eq!(len % 2, 0, "even value length");
        seen.push((elem, vr, m[pos + 8..pos + 8 + len].to_vec()));
        pos += 8 + len;
    }
    assert_eq!(pos, m.len());
    let elems: Vec<u16> = seen.iter().map(|s| s.0).collect();
    assert_eq!(elems, [0x0002, 0x0003, 0x0010, 0x0012, 0x0013]);
    assert_eq!(seen[0].1, *b"UI");
    assert_eq!(
        seen[0].2,
        format!("{SC}\0").into_bytes(),
        "odd UID is NUL-padded"
    );
    assert_eq!(seen[1].2, format!("{INST}\0").into_bytes());
    assert_eq!(seen[2].2, format!("{TS_IMPLICIT_VR_LE}\0").into_bytes());
    assert_eq!(
        seen[3].2,
        IMPLEMENTATION_CLASS_UID.as_bytes().to_vec(),
        "even UID is not padded"
    );
    assert_eq!(seen[4].1, *b"SH");
    assert_eq!(seen[4].2, b"NEXUSAI_1 ");
}

#[test]
fn implementation_identity_is_well_formed() {
    assert!(uid_ok(IMPLEMENTATION_CLASS_UID.as_bytes()));
    assert!(IMPLEMENTATION_CLASS_UID.starts_with("2.25."));
    assert!(IMPLEMENTATION_VERSION_NAME.len() <= 16);
}

#[test]
fn file_meta_round_trips_and_leaves_the_dataset_untouched() {
    let o = Obj::default();
    let px = [1u8, 2, 3, 4];
    let f = part10(&o, &mono8(&px, 2, 2));
    let meta = parse_file_meta(&f[..f.len().min(META_PREFIX_LEN)], f.len() as u64).unwrap();
    assert_eq!(meta.transfer_syntax, TS_IMPLICIT_VR_LE.as_bytes());
    assert_eq!(meta.sop_class, SC.as_bytes());
    assert_eq!(meta.sop_instance, INST.as_bytes());
    let mut dataset = head(&o);
    dataset.extend_from_slice(&image_group(&mono8(&px, 2, 2)));
    assert_eq!(
        &f[meta.dataset_off..],
        &dataset[..],
        "data set bytes unchanged"
    );
}

#[test]
fn file_meta_refusals() {
    assert_eq!(
        build_file_meta("1.2.x", INST, TS_IMPLICIT_VR_LE),
        Err(FileError::BadUid)
    );
    assert_eq!(
        build_file_meta(SC, "", TS_IMPLICIT_VR_LE),
        Err(FileError::BadUid)
    );
    let long = "1".repeat(65);
    assert_eq!(
        build_file_meta(SC, &long, TS_IMPLICIT_VR_LE),
        Err(FileError::BadUid)
    );

    let m = build_file_meta(SC, INST, TS_IMPLICIT_VR_LE).unwrap();
    // A raw data set (what the SCP stored before 2026-12-12) is not Part 10.
    let raw = head(&Obj::default());
    assert_eq!(
        parse_file_meta(&raw, raw.len() as u64),
        Err(FileError::NotPart10)
    );
    assert_eq!(parse_file_meta(&m[..100], 100), Err(FileError::NotPart10));
    // Cut inside group 0002, file ends there.
    assert_eq!(parse_file_meta(&m[..200], 200), Err(FileError::BadMeta));
    // Group 0002 running past the prefix of a longer file.
    assert_eq!(
        parse_file_meta(&m[..200], 9000),
        Err(FileError::MetaTooLong)
    );
    assert_eq!(parse_file_meta(&m, 9000), Err(FileError::MetaTooLong));
    // No transfer syntax.
    let mut no_ts = m[..158].to_vec();
    no_ts.extend_from_slice(&[0x08, 0x00, 0x16, 0x00, 0, 0, 0, 0]);
    assert_eq!(
        parse_file_meta(&no_ts, no_ts.len() as u64),
        Err(FileError::BadMeta)
    );
    // A wrong (0002,0000) does not move the data-set offset.
    let mut f = m.clone();
    f[140] = 0xFF;
    f.extend_from_slice(&head(&Obj::default()));
    assert_eq!(
        parse_file_meta(&f, f.len() as u64).unwrap().dataset_off,
        m.len()
    );
}

#[test]
fn store_names_fit_the_file_system() {
    let digest = [0xABu8; 32];
    let (n, len) = store_file_name(INST, &digest);
    assert_eq!(&n[..len], format!("{INST}.dcm").as_bytes());
    // 28 characters is the longest UID that still fits "<uid>.dcm".
    let uid28 = "1.2.840.113619.2.55.3.123456";
    assert_eq!(uid28.len(), 28);
    let (n, len) = store_file_name(uid28, &digest);
    assert_eq!(len, 32);
    assert_eq!(&n[..len], format!("{uid28}.dcm").as_bytes());
    // A real-world 64-character UID gets the hashed name.
    let uid64 = "1.2.840.113619.2.55.3.2831164355.123.1512345678.987.123456789012";
    assert_eq!(uid64.len(), 64);
    let (n, len) = store_file_name(uid64, &digest);
    assert_eq!(&n[..len], b"u-abababababababababababab.dcm");
    assert!(len <= STORE_NAME_MAX);
    // Never a path separator, whatever the "UID".
    let (n, len) = store_file_name("../../etc", &digest);
    assert!(!n[..len].contains(&b'/'));
    assert_eq!(&n[..2], b"u-");
}

// ── 2. Data-set walk ────────────────────────────────────────────────────────

fn tag(out: &mut Vec<u8>, t: u32, len: u32) {
    out.extend_from_slice(&((t >> 16) as u16).to_le_bytes());
    out.extend_from_slice(&(t as u16).to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
}

#[test]
fn walker_skips_undefined_length_sequences() {
    let mut d = Vec::new();
    el(&mut d, 0x0008, 0x0016, SC.as_bytes());
    // (0008,1140) undefined-length SQ > undefined item > nested defined SQ
    // element + a defined-length item.
    tag(&mut d, 0x0008_1140, 0xFFFF_FFFF);
    tag(&mut d, 0xFFFE_E000, 0xFFFF_FFFF);
    el(&mut d, 0x0008, 0x1150, b"1.2.3");
    tag(&mut d, 0x0008_1199, 0xFFFF_FFFF);
    tag(&mut d, 0xFFFE_E000, 8);
    tag(&mut d, 0x0008_0018, 0);
    tag(&mut d, 0xFFFE_E0DD, 0);
    tag(&mut d, 0xFFFE_E00D, 0);
    tag(&mut d, 0xFFFE_E000, 0);
    tag(&mut d, 0xFFFE_E0DD, 0);
    el(&mut d, 0x0010, 0x0020, b"MRN-0001");

    let mut w = Walker::new(&d[..], 0);
    let mut tags = Vec::new();
    while let Some(e) = w.next_elem().unwrap() {
        tags.push((e.tag, e.undefined));
    }
    assert_eq!(
        tags,
        [
            (0x0008_0016, false),
            (0x0008_1140, true),
            (0x0010_0020, false)
        ]
    );
    // The nested SOP Instance UID inside the sequence is not a key of the
    // object.
    let keys = scan_keys(&d[..], 0).unwrap();
    assert_eq!(keys.get(Key::SopInstanceUid), b"");
    assert_eq!(keys.get(Key::PatientId), b"MRN-0001");
}

#[test]
fn walker_refuses_damage() {
    // Nesting deeper than MAX_DEPTH.
    let mut d = Vec::new();
    for _ in 0..MAX_DEPTH {
        tag(&mut d, 0x0008_1140, 0xFFFF_FFFF);
        tag(&mut d, 0xFFFE_E000, 0xFFFF_FFFF);
    }
    assert_eq!(scan_keys(&d[..], 0).unwrap_err(), FileError::Malformed);
    // A sequence that never ends.
    let mut d = Vec::new();
    tag(&mut d, 0x0008_1140, 0xFFFF_FFFF);
    tag(&mut d, 0xFFFE_E000, 0);
    assert_eq!(scan_keys(&d[..], 0).unwrap_err(), FileError::Truncated);
    // A delimiter at top level.
    let mut d = Vec::new();
    tag(&mut d, 0xFFFE_E0DD, 0);
    assert_eq!(scan_keys(&d[..], 0).unwrap_err(), FileError::Malformed);
    // A value longer than the data set.
    let mut d = Vec::new();
    tag(&mut d, 0x0008_0018, 400);
    d.extend_from_slice(b"1.2");
    assert_eq!(scan_keys(&d[..], 0).unwrap_err(), FileError::Truncated);
    // A length that would wrap the offset.
    let mut d = Vec::new();
    tag(&mut d, 0x0008_0018, 0xFFFF_FFFE);
    assert_eq!(scan_keys(&d[..], 0).unwrap_err(), FileError::Truncated);
    // An over-long key value.
    let mut d = Vec::new();
    el(&mut d, 0x0010, 0x0010, &[b'A'; 400]);
    assert_eq!(scan_keys(&d[..], 0).unwrap_err(), FileError::KeyTooLong);
    // Too many elements before the last key.
    let mut d = Vec::new();
    for _ in 0..=MAX_ELEMENTS {
        tag(&mut d, 0x0008_0008, 0);
    }
    assert_eq!(
        scan_keys(&d[..], 0).unwrap_err(),
        FileError::TooManyElements
    );
}

/// A source that records how far it was read.
struct Spy<'a> {
    data: &'a [u8],
    high: u64,
    bytes: u64,
}

impl Source for &mut Spy<'_> {
    fn total_len(&self) -> u64 {
        self.data.len() as u64
    }
    fn read_at(&mut self, off: u64, out: &mut [u8]) -> usize {
        let mut d = self.data;
        let n = d.read_at(off, out);
        self.high = self.high.max(off + n as u64);
        self.bytes += n as u64;
        n
    }
}

#[test]
fn scan_keys_reads_the_attributes_and_never_the_pixel_data() {
    let o = Obj::default();
    let px = vec![0x55u8; 512 * 512];
    let f = part10(&o, &mono8(&px, 512, 512));
    let meta = parse_file_meta(&f[..META_PREFIX_LEN], f.len() as u64).unwrap();
    let mut spy = Spy {
        data: &f,
        high: 0,
        bytes: 0,
    };
    let keys = scan_keys(&mut spy, meta.dataset_off as u64).unwrap();
    assert_eq!(keys.get(Key::SopClassUid), SC.as_bytes());
    assert_eq!(keys.get(Key::SopInstanceUid), INST.as_bytes());
    assert_eq!(keys.get(Key::StudyDate), b"20261201");
    assert_eq!(keys.get(Key::StudyTime), b"101500");
    assert_eq!(keys.get(Key::AccessionNumber), b"ACC1");
    assert_eq!(keys.get(Key::Modality), b"OT");
    assert_eq!(keys.get(Key::PatientName), b"DOE^JANE");
    assert_eq!(keys.get(Key::PatientId), b"MRN-0001");
    assert_eq!(keys.get(Key::StudyInstanceUid), STUDY_A.as_bytes());
    assert_eq!(keys.get(Key::StudyId), b"S1");
    assert_eq!(keys.get(Key::SeriesNumber), b"2");
    assert_eq!(keys.get(Key::InstanceNumber), b"1");
    assert_eq!(keys.charset, b"ISO_IR 100");
    assert!(
        spy.high < 1024,
        "read stopped at {} of {}",
        spy.high,
        f.len()
    );
    assert!(spy.bytes < 1024);
}

// ── 3. Image decode ─────────────────────────────────────────────────────────

#[test]
fn decodes_monochrome_8_bit() {
    let px = [0u8, 10, 200, 255, 7, 9];
    let img = decode_image(&part10(&Obj::default(), &mono8(&px, 2, 3))).unwrap();
    assert_eq!(
        (img.width, img.height, img.channels, img.bits),
        (3, 2, 1, 8)
    );
    assert_eq!(img.pixels, px);
    assert_eq!(img.to_gray8().unwrap(), px);

    // MONOCHROME1: larger stored value = darker, so it is inverted.
    let mut i = mono8(&px, 2, 3);
    i.photometric = b"MONOCHROME1";
    let img = decode_image(&part10(&Obj::default(), &i)).unwrap();
    assert_eq!(img.pixels, [255, 245, 55, 0, 248, 246]);
}

#[test]
fn decodes_monochrome_16_bit_with_12_bits_stored() {
    // 0x0FFF, 0x0000, 0x0800 and one sample with junk above bit 11.
    let px = [0xFF, 0x0F, 0x00, 0x00, 0x00, 0x08, 0x34, 0xF2];
    let mut i = mono8(&px, 2, 2);
    i.alloc = 16;
    i.stored = 12;
    i.high = 11;
    let img = decode_image(&part10(&Obj::default(), &i)).unwrap();
    assert_eq!(
        (
            img.width,
            img.height,
            img.channels,
            img.bits,
            img.bits_stored
        ),
        (2, 2, 1, 16, 12)
    );
    assert_eq!(img.pixels, [0xFF, 0x0F, 0x00, 0x00, 0x00, 0x08, 0x34, 0x02]);
    assert_eq!(img.to_gray8().unwrap(), [255, 0, 127, 35]);

    i.photometric = b"MONOCHROME1";
    let img = decode_image(&part10(&Obj::default(), &i)).unwrap();
    assert_eq!(img.pixels, [0x00, 0x00, 0xFF, 0x0F, 0xFF, 0x07, 0xCB, 0x0D]);

    // Full 16 bits stored.
    let mut i = mono8(&px, 2, 2);
    i.alloc = 16;
    i.stored = 16;
    i.high = 15;
    assert_eq!(
        decode_image(&part10(&Obj::default(), &i)).unwrap().pixels,
        px
    );
}

#[test]
fn decodes_rgb_in_both_planar_configurations() {
    // 2 x 2: red, green / blue, white.
    let interleaved = [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
    let planar = [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255];
    let mut i = mono8(&interleaved, 2, 2);
    i.samples = 3;
    i.photometric = b"RGB";
    i.planar = Some(0);
    let a = decode_image(&part10(&Obj::default(), &i)).unwrap();
    assert_eq!((a.width, a.height, a.channels, a.bits), (2, 2, 3, 8));
    assert_eq!(a.pixels, interleaved);
    i.planar = Some(1);
    i.pixels = &planar;
    let b = decode_image(&part10(&Obj::default(), &i)).unwrap();
    assert_eq!(b.pixels, interleaved, "planar 1 is re-interleaved");
    assert_eq!(a.to_gray8().unwrap(), [76, 149, 28, 255]);
}

#[test]
fn odd_pixel_length_carries_one_pad_byte() {
    let px = [1u8, 2, 3];
    let img = decode_image(&part10(&Obj::default(), &mono8(&px, 1, 3))).unwrap();
    assert_eq!(img.pixels, px);
}

fn code(f: &[u8]) -> &'static str {
    decode_image(f).unwrap_err().code()
}

#[test]
fn decode_refusals_have_stable_codes() {
    let o = Obj::default();
    let px = [1u8, 2, 3, 4];
    let ok = mono8(&px, 2, 2);

    // DC01: a raw data set, no Part 10 header.
    let mut raw = head(&o);
    raw.extend_from_slice(&image_group(&ok));
    assert_eq!(code(&raw), "DC01");
    assert_eq!(code(&[]), "DC01");

    // DC02: every transfer syntax the leaf does not walk.  (Explicit VR LE
    // and JPEG Baseline are walked since 2026-12-12: section 7; lossless
    // JPEG and RLE since 2026-12-13.)
    for ts in [
        "1.2.840.10008.1.2.2",    // Explicit VR BE
        "1.2.840.10008.1.2.4.80", // JPEG-LS
        "1.2.840.10008.1.2.4.90", // JPEG 2000
        "1.2.840.10008.1.2.1.99", // deflate
    ] {
        let mut f = build_file_meta(SC, INST, ts).unwrap();
        f.extend_from_slice(&head(&o));
        f.extend_from_slice(&image_group(&ok));
        assert_eq!(code(&f), "DC02", "{ts}");
    }

    // DC03: data set cut inside an element.
    let f = part10(&o, &ok);
    assert_eq!(code(&f[..f.len() - 3]), "DC03");

    // DC04: a required attribute is missing.
    let mut f = build_file_meta(SC, INST, TS_IMPLICIT_VR_LE).unwrap();
    f.extend_from_slice(&head(&o));
    us(&mut f, 0x0028, 0x0010, 2);
    us(&mut f, 0x0028, 0x0011, 2);
    el(&mut f, 0x7FE0, 0x0010, &px);
    assert_eq!(code(&f), "DC04");
    let mut i = mono8(&px, 2, 2);
    i.samples = 3;
    i.photometric = b"RGB";
    assert_eq!(
        code(&part10(&o, &i)),
        "DC04",
        "RGB without Planar Configuration"
    );

    // DC05: photometric interpretations that need a palette or a colour
    // transform, and mismatched sample counts.
    for (samples, p) in [
        (1u16, &b"PALETTE COLOR"[..]),
        (3, b"YBR_FULL"),
        (3, b"YBR_FULL_422"),
        (3, b"MONOCHROME2"),
        (1, b"RGB"),
        (4, b"ARGB"),
    ] {
        let mut i = mono8(&px, 2, 2);
        i.samples = samples;
        i.photometric = p;
        i.planar = Some(0);
        assert_eq!(code(&part10(&o, &i)), "DC05");
    }
    let mut i = mono8(&[0u8; 12], 2, 2);
    i.samples = 3;
    i.photometric = b"RGB";
    i.planar = Some(2);
    assert_eq!(code(&part10(&o, &i)), "DC05");

    // DC06: depth, alignment, sign.
    for (alloc, stored, high, repr) in [
        (0u16, 0u16, 0u16, 0u16),
        (1, 1, 0, 0),
        (12, 12, 11, 0),
        (32, 32, 31, 0),
        (8, 9, 8, 0),
        (8, 0, 0, 0),
        (16, 12, 15, 0), // high-aligned samples
        (8, 8, 7, 1),    // signed
    ] {
        let mut i = mono8(&px, 2, 2);
        (i.alloc, i.stored, i.high, i.repr) = (alloc, stored, high, repr);
        assert_eq!(
            code(&part10(&o, &i)),
            "DC06",
            "{alloc}/{stored}/{high}/{repr}"
        );
    }
    let mut i = mono8(&[0u8; 24], 2, 2);
    (i.samples, i.photometric, i.planar) = (3, b"RGB", Some(0));
    (i.alloc, i.stored, i.high) = (16, 16, 15);
    assert_eq!(code(&part10(&o, &i)), "DC06", "16-bit RGB");

    // DC07: multi-frame.
    let mut f = build_file_meta(SC, INST, TS_IMPLICIT_VR_LE).unwrap();
    f.extend_from_slice(&head(&o));
    us(&mut f, 0x0028, 0x0002, 1);
    el(&mut f, 0x0028, 0x0004, b"MONOCHROME2");
    el(&mut f, 0x0028, 0x0008, b"2");
    us(&mut f, 0x0028, 0x0010, 2);
    us(&mut f, 0x0028, 0x0011, 2);
    us(&mut f, 0x0028, 0x0100, 8);
    us(&mut f, 0x0028, 0x0101, 8);
    us(&mut f, 0x0028, 0x0102, 7);
    us(&mut f, 0x0028, 0x0103, 0);
    el(&mut f, 0x7FE0, 0x0010, &[0u8; 8]);
    assert_eq!(code(&f), "DC07");

    // DC08: dimensions.
    assert_eq!(code(&part10(&o, &mono8(&px, 0, 4))), "DC08");
    assert_eq!(code(&part10(&o, &mono8(&px, 4097, 1))), "DC08");

    // DC09: pixel data missing, short, long, or encapsulated.
    assert_eq!(code(&part10(&o, &mono8(&px[..2], 2, 2))), "DC09");
    assert_eq!(code(&part10(&o, &mono8(&[0u8; 8], 2, 2))), "DC09");
    let mut f = build_file_meta(SC, INST, TS_IMPLICIT_VR_LE).unwrap();
    f.extend_from_slice(&head(&o));
    let g = image_group(&ok);
    f.extend_from_slice(&g[..g.len() - 12]); // drop (7FE0,0010)
    assert_eq!(code(&f), "DC09");
    tag(&mut f, 0x7FE0_0010, 0xFFFF_FFFF);
    tag(&mut f, 0xFFFE_E000, 0);
    tag(&mut f, 0xFFFE_E000, 4);
    f.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xD9]);
    tag(&mut f, 0xFFFE_E0DD, 0);
    assert_eq!(code(&f), "DC09", "encapsulated pixel data");
}

#[test]
fn damaged_files_never_panic() {
    let px = [9u8; 64];
    let good = part10(&Obj::default(), &mono8(&px, 8, 8));
    let mut seed = 0x2026_1212u32;
    for cut in 0..good.len() {
        let _ = decode_image(&good[..cut]);
        let p = &good[..cut.min(META_PREFIX_LEN)];
        if let Ok(m) = parse_file_meta(p, cut as u64) {
            let _ = scan_keys(&good[..cut], m.dataset_off as u64);
        }
    }
    for _ in 0..20_000 {
        let mut f = good.clone();
        for _ in 0..1 + lcg(&mut seed) % 4 {
            let at = lcg(&mut seed) as usize % f.len();
            f[at] = lcg(&mut seed) as u8;
        }
        let _ = decode_image(&f);
        if let Ok(m) = parse_file_meta(&f, f.len() as u64) {
            let _ = scan_keys(&f[..], m.dataset_off as u64);
        }
        // The same bytes as a peer's identifier.
        let _ = parse_query(&f[132..]);
    }
}

// ── 4. C-FIND identifier ────────────────────────────────────────────────────

fn ident(level: &[u8], keys: &[(u16, u16, &[u8])]) -> Vec<u8> {
    let mut all: Vec<(u16, u16, &[u8])> = keys.to_vec();
    if !level.is_empty() {
        all.push((0x0008, 0x0052, level));
    }
    all.sort_by_key(|k| (k.0, k.1));
    let mut d = Vec::new();
    for (g, e, v) in all {
        el(&mut d, g, e, v);
    }
    d
}

#[test]
fn query_levels_and_rules() {
    let q = parse_query(&ident(
        b"STUDY",
        &[
            (0x0008, 0x0005, b"ISO_IR 100"),
            (0x0008, 0x0020, b"20261101-20261231"),
            (0x0008, 0x0030, b""),
            (0x0008, 0x0050, b""),
            (0x0010, 0x0010, b"DOE^J*"),
            (0x0010, 0x0020, b"MRN-0001"),
            (0x0020, 0x000D, b""),
            // Below the level, empty: dropped, not returned.
            (0x0020, 0x000E, b""),
            // Not a supported key, empty: ignored.
            (0x0010, 0x0030, b""),
        ],
    ))
    .unwrap();
    assert_eq!(q.level, Level::Study);
    let got: Vec<(Key, Match)> = q.keys.iter().map(|k| (k.key, k.rule.clone())).collect();
    assert_eq!(
        got,
        [
            (
                Key::StudyDate,
                Match::DateRange(Some(*b"20261101"), Some(*b"20261231"))
            ),
            (Key::StudyTime, Match::Universal),
            (Key::AccessionNumber, Match::Universal),
            (Key::PatientName, Match::Wild(b"DOE^J*".to_vec())),
            (Key::PatientId, Match::Exact(b"MRN-0001".to_vec())),
            (Key::StudyInstanceUid, Match::Universal),
        ]
    );

    let q = parse_query(&ident(
        b"IMAGE ",
        &[
            (0x0008, 0x0018, b"1.2.3\\1.2.4"),
            (0x0008, 0x0020, b"20261201"),
            (0x0008, 0x0060, b"O?"),
            (0x0020, 0x0013, b" 7"),
            (0x0008, 0x0000, &[4, 0, 0, 0]),
        ],
    ))
    .unwrap();
    assert_eq!(q.level, Level::Image);
    let rules: Vec<Match> = q.keys.iter().map(|k| k.rule.clone()).collect();
    assert_eq!(
        rules,
        [
            Match::UidList(vec![b"1.2.3".to_vec(), b"1.2.4".to_vec()]),
            Match::DateRange(Some(*b"20261201"), Some(*b"20261201")),
            Match::Wild(b"O?".to_vec()),
            Match::Number(7),
        ]
    );

    // Open-ended date ranges.
    let q = parse_query(&ident(b"STUDY", &[(0x0008, 0x0020, b"-20261231")])).unwrap();
    assert_eq!(q.keys[0].rule, Match::DateRange(None, Some(*b"20261231")));
    let q = parse_query(&ident(b"STUDY", &[(0x0008, 0x0020, b"20261101-")])).unwrap();
    assert_eq!(q.keys[0].rule, Match::DateRange(Some(*b"20261101"), None));
    // An empty identifier apart from the level: everything at that level.
    assert!(parse_query(&ident(b"SERIES", &[])).unwrap().keys.is_empty());
}

fn refusal(level: &[u8], keys: &[(u16, u16, &[u8])]) -> (QueryRefusal, u16) {
    let r = parse_query(&ident(level, keys)).unwrap_err();
    (r, r.status())
}

#[test]
fn query_refusals_and_their_status() {
    use QueryRefusal::*;
    assert_eq!(refusal(b"", &[(0x0010, 0x0020, b"X")]), (NoLevel, 0xA900));
    assert_eq!(refusal(b"PATIENT", &[]), (BadLevel, 0xA900));
    assert_eq!(refusal(b"study", &[]), (BadLevel, 0xA900));
    // A value on a key below the level.
    assert_eq!(
        refusal(b"STUDY", &[(0x0020, 0x000E, b"1.2.3")]),
        (KeyBelowLevel, 0xA900)
    );
    assert_eq!(
        refusal(b"SERIES", &[(0x0008, 0x0018, b"1.2.3")]),
        (KeyBelowLevel, 0xA900)
    );
    // A value on an attribute this SCP cannot match is never ignored.
    assert_eq!(
        refusal(b"STUDY", &[(0x0010, 0x0030, b"19700101")]),
        (UnsupportedKey, 0xC001)
    );
    assert_eq!(
        refusal(b"STUDY", &[(0x0008, 0x0090, b"SMITH*")]),
        (UnsupportedKey, 0xC001)
    );
    // Matching forms that are not implemented.
    for (g, e, v) in [
        (0x0008u16, 0x0030u16, &b"1015"[..]),   // StudyTime value
        (0x0008, 0x0030, b"080000-120000"),     // StudyTime range
        (0x0008, 0x0020, b"2026"),              // partial date
        (0x0008, 0x0020, b"20261301"),          // month 13
        (0x0008, 0x0020, b"-"),                 // empty range
        (0x0008, 0x0020, b"20261231-20261101"), // reversed range
        (0x0008, 0x0020, b"2026*"),             // wildcard on a date
        (0x0020, 0x000D, b"1.2.*"),             // wildcard on a UID
        (0x0020, 0x000D, b"1.2.3\\"),           // empty list member
        (0x0010, 0x0020, b"A\\B"),              // multi-value text
        (0x0020, 0x0010, b"S\\T"),
    ] {
        assert_eq!(
            refusal(b"STUDY", &[(g, e, v)]),
            (UnsupportedMatch, 0xC002),
            "{g:04x},{e:04x}"
        );
    }
    assert_eq!(
        refusal(b"IMAGE", &[(0x0020, 0x0013, b"1*")]),
        (UnsupportedMatch, 0xC002)
    );
    let list = (0..=MAX_UID_LIST)
        .map(|i| format!("1.2.{i}"))
        .collect::<Vec<_>>()
        .join("\\");
    assert_eq!(
        refusal(b"STUDY", &[(0x0020, 0x000D, list.as_bytes())]),
        (UnsupportedMatch, 0xC002)
    );

    // Sequences (undefined length) and structural damage.
    let mut d = ident(b"STUDY", &[]);
    tag(&mut d, 0x0040_0275, 0xFFFF_FFFF);
    tag(&mut d, 0xFFFE_E0DD, 0);
    assert_eq!(parse_query(&d).unwrap_err(), UnsupportedKey);
    let d = ident(b"STUDY", &[(0x0010, 0x0020, b"MRN-0001")]);
    assert_eq!(parse_query(&d[..d.len() - 2]).unwrap_err().status(), 0xC000);
    let mut twice = ident(b"STUDY", &[(0x0010, 0x0020, b"A")]);
    el(&mut twice, 0x0010, 0x0020, b"B");
    assert_eq!(parse_query(&twice).unwrap_err(), Malformed);
    let mut two_levels = ident(b"STUDY", &[]);
    el(&mut two_levels, 0x0008, 0x0052, b"SERIES");
    assert_eq!(parse_query(&two_levels).unwrap_err(), Malformed);
    let long = vec![b'A'; MAX_KEY_VALUE + 2];
    assert_eq!(
        parse_query(&ident(b"STUDY", &[(0x0010, 0x0010, &long)])).unwrap_err(),
        Malformed
    );
    let mut big = ident(b"STUDY", &[]);
    for _ in 0..MAX_QUERY_ELEMENTS {
        tag(&mut big, 0x0010_0030, 0);
    }
    assert_eq!(parse_query(&big).unwrap_err(), Malformed);
    assert_eq!(
        parse_query(&vec![0u8; MAX_IDENTIFIER_LEN + 8]).unwrap_err(),
        Malformed
    );
    // No reason text carries a value.
    for r in [
        Malformed,
        NoLevel,
        BadLevel,
        KeyBelowLevel,
        UnsupportedKey,
        UnsupportedMatch,
        OutOfMemory,
    ] {
        assert!(r.reason().len() <= 64 && r.reason().is_ascii());
    }
}

// ── 5. Matching and responses ───────────────────────────────────────────────

fn keys_of(o: &Obj) -> ObjectKeys {
    scan_keys(&head(o)[..], 0).unwrap()
}

fn matches(level: &[u8], keys: &[(u16, u16, &[u8])], o: &Obj) -> bool {
    query_matches(&parse_query(&ident(level, keys)).unwrap(), &keys_of(o))
}

#[test]
fn matching_forms() {
    let o = Obj::default();
    // Universal.
    assert!(matches(b"STUDY", &[(0x0010, 0x0020, b"")], &o));
    // Exact, case-sensitive, padding ignored.
    assert!(matches(b"STUDY", &[(0x0010, 0x0020, b"MRN-0001")], &o));
    assert!(matches(b"STUDY", &[(0x0010, 0x0020, b"MRN-0001 ")], &o));
    assert!(!matches(b"STUDY", &[(0x0010, 0x0020, b"mrn-0001")], &o));
    assert!(!matches(b"STUDY", &[(0x0010, 0x0020, b"MRN-000")], &o));
    // Wildcards.
    for (p, want) in [
        (&b"*"[..], true),
        (b"MRN*", true),
        (b"*0001", true),
        (b"M*-*1", true),
        (b"MRN-000?", true),
        (b"MRN-00?", false),
        (b"?RN-0001", true),
        (b"*X*", false),
        (b"MRN-0001*", true),
        (b"MRN-0001?", false),
        (b"**M**1**", true),
    ] {
        assert_eq!(
            matches(b"STUDY", &[(0x0010, 0x0020, p)], &o),
            want,
            "{:?}",
            core::str::from_utf8(p)
        );
    }
    // Person names: trailing component delimiters do not matter.
    assert!(matches(b"STUDY", &[(0x0010, 0x0010, b"DOE^JANE")], &o));
    assert!(matches(b"STUDY", &[(0x0010, 0x0010, b"DOE^JANE^^^")], &o));
    assert!(matches(b"STUDY", &[(0x0010, 0x0010, b"DOE^*")], &o));
    assert!(!matches(b"STUDY", &[(0x0010, 0x0010, b"DOE")], &o));
    let padded = Obj {
        patient_name: "DOE^JANE^^^",
        ..Obj::default()
    };
    assert!(matches(b"STUDY", &[(0x0010, 0x0010, b"DOE^JANE")], &padded));
    // UIDs: single and list.
    assert!(matches(
        b"STUDY",
        &[(0x0020, 0x000D, STUDY_A.as_bytes())],
        &o
    ));
    assert!(!matches(
        b"STUDY",
        &[(0x0020, 0x000D, STUDY_B.as_bytes())],
        &o
    ));
    let list = format!("{STUDY_B}\\{STUDY_A}");
    assert!(matches(b"STUDY", &[(0x0020, 0x000D, list.as_bytes())], &o));
    // A UID that is a prefix of the stored one is not a match.
    assert!(!matches(
        b"STUDY",
        &[(0x0020, 0x000D, b"1.2.826.0.1.3680043.9.7.1")],
        &o
    ));
    // Dates: single day and inclusive ranges.
    assert!(matches(b"STUDY", &[(0x0008, 0x0020, b"20261201")], &o));
    assert!(!matches(b"STUDY", &[(0x0008, 0x0020, b"20261202")], &o));
    assert!(matches(
        b"STUDY",
        &[(0x0008, 0x0020, b"20261201-20261201")],
        &o
    ));
    assert!(matches(b"STUDY", &[(0x0008, 0x0020, b"20260101-")], &o));
    assert!(!matches(b"STUDY", &[(0x0008, 0x0020, b"20261202-")], &o));
    assert!(matches(b"STUDY", &[(0x0008, 0x0020, b"-20261201")], &o));
    assert!(!matches(b"STUDY", &[(0x0008, 0x0020, b"-20261130")], &o));
    // A stored date that is not YYYYMMDD matches no date rule, but a
    // universal key still returns the object.
    let odd = Obj {
        date: "2026.12.01",
        ..Obj::default()
    };
    assert!(!matches(b"STUDY", &[(0x0008, 0x0020, b"20260101-")], &odd));
    assert!(matches(b"STUDY", &[(0x0008, 0x0020, b"")], &odd));
    // Integers compare by value.
    assert!(matches(b"IMAGE", &[(0x0020, 0x0013, b"1")], &o));
    assert!(matches(b"IMAGE", &[(0x0020, 0x0013, b"01")], &o));
    assert!(matches(b"IMAGE", &[(0x0020, 0x0013, b"+1")], &o));
    assert!(!matches(b"IMAGE", &[(0x0020, 0x0013, b"2")], &o));
    assert!(matches(b"SERIES", &[(0x0020, 0x0011, b"2")], &o));
    // Every key must match.
    assert!(!matches(
        b"STUDY",
        &[(0x0010, 0x0020, b"MRN-0001"), (0x0008, 0x0050, b"ACC2")],
        &o
    ));
    // An object without the attribute matches only the universal rule.
    let bare = scan_keys(&ident(b"", &[(0x0020, 0x000D, STUDY_A.as_bytes())])[..], 0).unwrap();
    let q = parse_query(&ident(b"STUDY", &[(0x0010, 0x0020, b"*")])).unwrap();
    assert!(query_matches(&q, &bare), "'*' matches an empty value");
    let q = parse_query(&ident(b"STUDY", &[(0x0010, 0x0020, b"?*")])).unwrap();
    assert!(!query_matches(&q, &bare));
}

/// Decode a response identifier back into (tag, value) pairs.
fn pairs(resp: &[u8]) -> Vec<(u32, Vec<u8>)> {
    let mut w = Walker::new(resp, 0);
    let mut out = Vec::new();
    while let Some(e) = w.next_elem().unwrap() {
        assert_eq!(e.len % 2, 0, "even value length");
        let s = e.value_off as usize;
        out.push((e.tag, resp[s..s + e.len as usize].to_vec()));
    }
    out
}

#[test]
fn collector_answers_one_response_per_entity() {
    let s1 = Obj::default();
    let s1b = Obj {
        inst: "1.2.826.0.1.3680043.9.7.1.2",
        instance_number: "2",
        ..Obj::default()
    };
    let s1c = Obj {
        inst: "1.2.826.0.1.3680043.9.7.1.3",
        series: "1.2.826.0.1.3680043.9.7.10.2",
        modality: "SC",
        ..Obj::default()
    };
    let s2 = Obj {
        inst: "1.2.826.0.1.3680043.9.7.1.4",
        study: STUDY_B,
        series: "1.2.826.0.1.3680043.9.7.20.1",
        patient_id: "MRN-0002",
        patient_name: "ROE^RICHARD",
        date: "20261105",
        ..Obj::default()
    };
    let all = [&s1, &s1b, &s1c, &s2];
    let run = |level: &[u8], keys: &[(u16, u16, &[u8])]| {
        let mut c = Collector::new(parse_query(&ident(level, keys)).unwrap());
        for o in all {
            c.offer(&keys_of(o), b"NEXUSAI");
        }
        assert!(!c.overflowed());
        c.results().iter().map(|r| pairs(r)).collect::<Vec<_>>()
    };

    // STUDY level: two studies, each once, in ascending tag order with the
    // level, the retrieve AE title and the object's character set.
    let r = run(
        b"STUDY",
        &[
            (0x0010, 0x0020, b""),
            (0x0020, 0x000D, b""),
            (0x0008, 0x0020, b""),
        ],
    );
    assert_eq!(r.len(), 2);
    assert_eq!(
        r[0],
        [
            (0x0008_0005, b"ISO_IR 100".to_vec()),
            (0x0008_0020, b"20261201".to_vec()),
            (0x0008_0052, b"STUDY ".to_vec()),
            (0x0008_0054, b"NEXUSAI ".to_vec()),
            (0x0010_0020, b"MRN-0001".to_vec()),
            (0x0020_000D, STUDY_A.as_bytes().to_vec()),
        ]
    );
    assert_eq!(r[1][4].1, b"MRN-0002");
    assert_eq!(r[1][5].1, STUDY_B.as_bytes().to_vec());

    // A matching key narrows it; nothing but the asked study comes back.
    let r = run(
        b"STUDY",
        &[(0x0010, 0x0010, b"ROE*"), (0x0020, 0x000D, b"")],
    );
    assert_eq!(r.len(), 1);
    assert_eq!(r[0][3], (0x0010_0010, b"ROE^RICHARD ".to_vec()));
    assert!(run(b"STUDY", &[(0x0010, 0x0020, b"MRN-9999")]).is_empty());

    // SERIES level inside one study: two series.
    let r = run(
        b"SERIES",
        &[
            (0x0020, 0x000D, STUDY_A.as_bytes()),
            (0x0020, 0x000E, b""),
            (0x0008, 0x0060, b""),
        ],
    );
    assert_eq!(r.len(), 2);
    assert_eq!(r[0][3], (0x0008_0060, b"OT".to_vec()));
    assert_eq!(r[1][3], (0x0008_0060, b"SC".to_vec()));
    // The level and AE title go before a key with a higher tag even when no
    // lower key was asked.
    assert_eq!(r[0][1].0, 0x0008_0052);
    assert_eq!(r[0][2].0, 0x0008_0054);

    // IMAGE level: every object of the series; an odd UID is NUL-padded.
    let r = run(
        b"IMAGE",
        &[
            (0x0020, 0x000D, STUDY_A.as_bytes()),
            (0x0020, 0x000E, s1.series.as_bytes()),
            (0x0008, 0x0018, b""),
            (0x0020, 0x0013, b""),
        ],
    );
    assert_eq!(r.len(), 2);
    assert_eq!(r[0][1], (0x0008_0018, format!("{INST}\0").into_bytes()));
    assert_eq!(r[1].last().unwrap(), &(0x0020_0013, b"2 ".to_vec()));

    // An object without the level's UID belongs to no entity.
    let mut c = Collector::new(parse_query(&ident(b"STUDY", &[])).unwrap());
    c.offer(
        &scan_keys(&ident(b"", &[(0x0010, 0x0020, b"MRN-0001")])[..], 0).unwrap(),
        b"X",
    );
    assert!(c.results().is_empty());
}

#[test]
fn collector_hands_out_matches_in_groups_and_repeats_none() {
    let mut c = Collector::new(parse_query(&ident(b"STUDY", &[(0x0020, 0x000D, b"")])).unwrap());
    let offer = |c: &mut Collector, i: usize| {
        let study = format!("1.2.3.{i}");
        c.offer(
            &keys_of(&Obj {
                study: &study,
                ..Obj::default()
            }),
            b"X",
        );
    };
    let mut got = 0;
    for i in 0..MAX_FIND_RESULTS {
        offer(&mut c, i);
        if c.results().len() == 32 {
            got += c.take_results().len();
        }
    }
    got += c.take_results().len();
    assert!(!c.overflowed());
    assert_eq!((got, c.matched()), (MAX_FIND_RESULTS, MAX_FIND_RESULTS));
    // A study already handed out is not a new match.
    offer(&mut c, 0);
    assert!(c.results().is_empty() && !c.overflowed());
    // Past the cap the query fails instead of ending as if complete.
    offer(&mut c, MAX_FIND_RESULTS);
    assert!(c.overflowed());
    offer(&mut c, 1);
    assert!(c.results().is_empty());
}

// ── C-GET and the wider storage SCP (2026-12-23) ────────────────────────────

#[test]
fn retrieve_needs_the_unique_keys_of_its_level() {
    let get = |level: &[u8], keys: &[(u16, u16, &[u8])]| parse_retrieve(&ident(level, keys));
    let study = (0x0020u16, 0x000Du16, STUDY_A.as_bytes());
    let series = (0x0020u16, 0x000Eu16, b"1.2.3".as_slice());
    assert!(get(b"STUDY", &[study]).is_ok());
    assert!(get(b"SERIES", &[study, series]).is_ok());
    assert!(get(
        b"IMAGE",
        &[study, series, (0x0008, 0x0018, b"1.2.4\\1.2.5")]
    )
    .is_ok());
    let err = |level: &[u8], keys: &[(u16, u16, &[u8])]| get(level, keys).unwrap_err();
    // Nothing named, or a parent missing: never "everything".
    assert_eq!(err(b"STUDY", &[]), QueryRefusal::NoUniqueKey);
    assert_eq!(
        err(b"STUDY", &[(0x0020, 0x000D, b"")]),
        QueryRefusal::NoUniqueKey
    );
    assert_eq!(err(b"SERIES", &[series]), QueryRefusal::NoUniqueKey);
    assert_eq!(err(b"SERIES", &[study]), QueryRefusal::NoUniqueKey);
    assert_eq!(QueryRefusal::NoUniqueKey.status(), 0xA900);
    // A list above the level, and any key that would narrow the request.
    assert_eq!(
        err(b"SERIES", &[(0x0020, 0x000D, b"1.2\\1.3"), series]),
        QueryRefusal::UnsupportedMatch
    );
    assert_eq!(
        err(b"STUDY", &[(0x0010, 0x0020, b"MRN-0001"), study]),
        QueryRefusal::UnsupportedKey
    );
    // An empty key asks for nothing and is ignored.
    assert!(get(b"STUDY", &[(0x0010, 0x0020, b""), study]).is_ok());
}

#[test]
fn a_uid_list_may_be_longer_than_one_attribute_value() {
    let uids: Vec<String> = (0..100).map(|i| format!("{STUDY_A}.{i}")).collect();
    let q = parse_query(&ident(
        b"STUDY",
        &[(0x0020, 0x000D, uids.join("\\").as_bytes())],
    ))
    .unwrap();
    assert!(matches!(&q.keys[0].rule, Match::UidList(l) if l.len() == 100));
    let long = vec![b'A'; MAX_KEY_VALUE + 1];
    assert_eq!(
        parse_query(&ident(b"STUDY", &[(0x0010, 0x0020, &long)])).unwrap_err(),
        QueryRefusal::Malformed
    );
}

#[test]
fn cget_rsp_counts_status_and_failed_list() {
    use dicom::*;
    let ops = SubOps {
        remaining: 3,
        completed: 2,
        failed: 1,
        warning: 0,
    };
    let p = pairs(&build_cget_rsp(9, 0xFF00, ops, false, ""));
    let us = |tag: u32| p.iter().find(|(t, _)| *t == tag).map(|(_, v)| v.clone());
    assert_eq!(us(0x0100), Some(vec![0x10, 0x80]));
    assert_eq!(us(0x0120), Some(vec![9, 0]));
    assert_eq!(us(0x1020), Some(vec![3, 0]));
    assert_eq!(us(0x1021), Some(vec![2, 0]));
    assert_eq!(us(0x1022), Some(vec![1, 0]));
    // A final response has no Remaining count, and says when a list follows.
    let fin = build_cget_rsp(9, 0xB000, ops, true, "");
    assert!(!pairs(&fin).iter().any(|(t, _)| *t == 0x1020));
    let c = parse_dimse_command(&fin).unwrap();
    assert_ne!(c.command_data_set_type, 0x0101);
    assert_eq!((c.responded_to, c.status), (9, Some(0xB000)));
    // A response with no status must not read as Success.
    let bare = parse_dimse_command(&build_cfind_rq(1, SOP_STUDY_ROOT_GET)).unwrap();
    assert_eq!(bare.status, None);

    assert_eq!(retrieve_status(0, 0, 0), 0x0000);
    assert_eq!(retrieve_status(4, 0, 0), 0x0000);
    assert_eq!(retrieve_status(4, 1, 0), 0xB000);
    assert_eq!(retrieve_status(0, 4, 0), 0xA702);
    assert_eq!(
        pairs(&failed_uid_list(&[b"1.2".to_vec(), b"1.3.4".to_vec()]).unwrap()),
        vec![(0x0008_0058, b"1.2\\1.3.4\0".to_vec())]
    );
}

#[test]
fn a_data_set_sent_in_parts_ends_once() {
    use dicom::*;
    let part = |ends| build_pdata_part(5, false, &[7u8; 1000], ends, 512, 65536).unwrap();
    let controls = |mut b: &[u8]| {
        let mut out = Vec::new();
        while !b.is_empty() {
            let (_, body, used) = decode_pdu(b).unwrap();
            out.push(body[5]);
            b = &b[used..];
        }
        out
    };
    assert_eq!(controls(&part(false)), vec![0, 0]);
    assert_eq!(controls(&part(true)), vec![0, 2]);
}

#[test]
fn a_storage_client_with_its_whole_class_list_is_accepted() {
    use dicom::*;
    // 128 contexts, 12 syntaxes each: DCMTK and most PACS send such lists,
    // and one context over 8 rejected the association before 2026-12-23.
    let mut body = vec![0u8, 1, 0, 0];
    body.extend_from_slice(&[b' '; 32]);
    body.extend_from_slice(&[0; 32]);
    let item = |kind: u8, v: &[u8]| {
        let mut o = vec![kind, 0];
        o.extend_from_slice(&(v.len() as u16).to_be_bytes());
        o.extend_from_slice(v);
        o
    };
    for i in 0..128u16 {
        let class = STORAGE_CLASSES
            .get(usize::from(i))
            .copied()
            .unwrap_or("1.2.840.10008.5.1.4.1.1.11.1");
        let mut pc = vec![(2 * i + 1) as u8, 0, 0, 0];
        pc.extend(item(0x30, class.as_bytes()));
        for t in 0..12 {
            pc.extend(item(0x40, format!("1.2.840.10008.1.2.4.{t}").as_bytes()));
        }
        pc.extend(item(0x40, TS_IMPLICIT_VR_LE.as_bytes()));
        body.extend(item(0x20, &pc));
    }
    let role = |uid: &str, scu: u8, scp: u8| {
        let mut r = (uid.len() as u16).to_be_bytes().to_vec();
        r.extend_from_slice(uid.as_bytes());
        r.extend_from_slice(&[scu, scp]);
        item(0x54, &r)
    };
    let mut user = role(SOP_CT_IMAGE, 0, 1);
    user.extend(role(SOP_CT_IMAGE, 1, 1)); // repeated: the first counts
    user.extend(role("1.2.840.10008.5.1.4.1.1.11.1", 0, 1)); // not stored here
    body.extend(item(0x50, &user));
    let rq = parse_associate_rq(&body).unwrap();
    assert_eq!(rq.pres_contexts.len(), 128);
    let taken = rq
        .pres_contexts
        .iter()
        .filter(|pc| negotiate_pres_context(pc) == (PC_ACCEPTANCE, Some(TS_IMPLICIT_VR_LE)))
        .count();
    assert_eq!(taken, STORAGE_CLASSES.len());
    let class = storage_class_index(SOP_CT_IMAGE).unwrap();
    let want = RoleSelection {
        class,
        scu: false,
        scp: true,
    };
    assert_eq!(rq.roles, vec![want]);

    // The role goes back in the AC as it was proposed.
    let ac = build_associate_ac_ident(&[b' '; 16], &[b' '; 16], &[], 65536, "", "", &rq.roles);
    let ac = ac.unwrap();
    let sent = role(SOP_CT_IMAGE, 0, 1);
    assert!(ac.windows(sent.len()).any(|w| w == sent));

    // A role item whose UID length lies is refused.
    let mut bad = body.clone();
    let at = bad.len() - user.len() + 5;
    bad[at] += 1;
    assert!(parse_associate_rq(&bad).is_err());
}

#[test]
fn storage_tables_are_valid_and_every_syntax_can_be_searched() {
    use dicom::*;
    for (i, c) in STORAGE_CLASSES.iter().enumerate() {
        assert!(uid_ok(c.as_bytes()) && c.starts_with("1.2.840.10008.5.1.4.1.1."));
        assert_eq!(storage_class_index(c), Some(i), "listed twice: {c}");
    }
    // A report, a waveform and a radiotherapy plan are kept; video is not.
    for (uid, kept) in [
        ("88.33", true),
        ("9.1.1", true),
        ("481.5", true),
        ("77.1.1.1", false),
    ] {
        let uid = format!("1.2.840.10008.5.1.4.1.1.{uid}");
        assert_eq!(storage_class_index(&uid).is_some(), kept, "{uid}");
    }
    for ts in STORAGE_SYNTAXES {
        assert!(encoding_of(ts.as_bytes()).is_some(), "{ts}");
    }
    // Kept, but not decoded: the refusal is the transfer syntax.
    for ts in &STORAGE_SYNTAXES[6..] {
        let mut file = build_file_meta(SC, INST, ts).unwrap();
        file.extend_from_slice(&[0; 64]);
        assert_eq!(decode_image(&file).unwrap_err().code(), "DC02", "{ts}");
    }
}

// ── 6. DIMSE additions in dicom.rs ──────────────────────────────────────────

#[test]
fn find_is_negotiated_with_implicit_vr_only() {
    use dicom::*;
    let pc = |sop: &str, ts: &str| ParsedPresContext {
        id: 1,
        abstract_syntax: sop.into(),
        transfer_syntaxes: vec![ts.into()],
    };
    assert_eq!(
        negotiate_pres_context(&pc(SOP_STUDY_ROOT_FIND, TS_IMPLICIT_VR_LE)),
        (PC_ACCEPTANCE, Some(TS_IMPLICIT_VR_LE))
    );
    assert_eq!(
        negotiate_pres_context(&pc(SOP_STUDY_ROOT_FIND, TS_EXPLICIT_VR_LE)),
        (PC_TRANSFER_SYNTAXES_NOT_SUPPORTED, None)
    );
    // Study Root GET as FIND (2026-12-23).
    assert_eq!(
        negotiate_pres_context(&pc(SOP_STUDY_ROOT_GET, TS_IMPLICIT_VR_LE)),
        (PC_ACCEPTANCE, Some(TS_IMPLICIT_VR_LE))
    );
    assert_eq!(
        negotiate_pres_context(&pc(SOP_STUDY_ROOT_GET, TS_EXPLICIT_VR_LE)),
        (PC_TRANSFER_SYNTAXES_NOT_SUPPORTED, None)
    );
    // Patient Root FIND and Study Root MOVE stay rejected.
    for sop in [SOP_PATIENT_ROOT_QR, "1.2.840.10008.5.1.4.1.2.2.2"] {
        assert_eq!(
            negotiate_pres_context(&pc(sop, TS_IMPLICIT_VR_LE)),
            (PC_ABSTRACT_SYNTAX_NOT_SUPPORTED, None)
        );
    }
}

#[test]
fn cfind_rsp_command_sets() {
    use dicom::*;
    let pending = build_cfind_rsp(7, SOP_STUDY_ROOT_FIND, 0xFF00, true, "");
    let c = parse_dimse_command(&pending).unwrap();
    assert_eq!(c.command_field, CMD_C_FIND_RSP);
    assert_eq!(c.affected_sop_class_uid, SOP_STUDY_ROOT_FIND);
    assert_ne!(c.command_data_set_type, 0x0101, "an identifier follows");
    assert_eq!(c.command_group_length as usize, pending.len() - 12);
    let p = pairs(&pending);
    assert!(
        p.contains(&(0x0000_0120, vec![7, 0])),
        "message id being responded to"
    );
    assert!(p.contains(&(0x0000_0900, vec![0x00, 0xFF])));

    let fin = build_cfind_rsp(
        7,
        SOP_STUDY_ROOT_FIND,
        0xC002,
        false,
        "matching-form-unsupported",
    );
    let c = parse_dimse_command(&fin).unwrap();
    assert_eq!(c.command_data_set_type, 0x0101);
    let p = pairs(&fin);
    assert!(p.contains(&(0x0000_0900, vec![0x02, 0xC0])));
    assert!(p.contains(&(0x0000_0902, b"matching-form-unsupported ".to_vec())));
    // Success carries no comment.
    let ok = build_cfind_rsp(7, SOP_STUDY_ROOT_FIND, 0, false, "");
    assert!(!pairs(&ok).iter().any(|(t, _)| *t == 0x0000_0902));
}

#[test]
fn pdata_stream_respects_the_peer_pdu_limit() {
    use dicom::*;
    let payload: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
    for (peer, own, want_max) in [
        (0u32, 16384u32, 16384usize),
        (1024, 16384, 1024),
        (65536, 4096, 4096),
        (10, 16384, 256),
    ] {
        let stream = build_pdata_stream(3, false, &payload, peer, own).unwrap();
        let mut rest = &stream[..];
        let mut joined = Vec::new();
        let mut last_seen = false;
        while !rest.is_empty() {
            assert!(!last_seen, "nothing after the last fragment");
            let (ty, body, used) = decode_pdu(rest).unwrap();
            assert_eq!(ty, PDU_P_DATA_TF);
            assert!(
                body.len() <= want_max,
                "PDU body {} > {want_max}",
                body.len()
            );
            let pdv_len = u32::from_be_bytes([body[0], body[1], body[2], body[3]]) as usize;
            assert_eq!(pdv_len + 4, body.len(), "one PDV per PDU");
            assert_eq!(body[4], 3);
            assert_eq!(body[5] & 0x01, 0, "data, not command");
            last_seen = body[5] & 0x02 != 0;
            joined.extend_from_slice(&body[6..]);
            rest = &rest[used..];
        }
        assert!(last_seen);
        assert_eq!(joined, payload);
    }
    // An empty payload is still one (last) PDV.
    let s = build_pdata_stream(1, true, &[], 0, 16384).unwrap();
    let (_, body, used) = decode_pdu(&s).unwrap();
    assert_eq!((used, body[5]), (s.len(), 0x03));
}

#[test]
fn associate_ac_names_the_implementation() {
    use dicom::*;
    let called = pad_ae_title("NEXUSAI").unwrap();
    let calling = pad_ae_title("SCU").unwrap();
    let replies = [PresContextReply {
        id: 1,
        result: PC_ACCEPTANCE,
        transfer_syntax: TS_IMPLICIT_VR_LE,
    }];
    let plain = build_associate_ac(&called, &calling, &replies, 65536).unwrap();
    let ident = build_associate_ac_ident(
        &called,
        &calling,
        &replies,
        65536,
        IMPLEMENTATION_CLASS_UID,
        IMPLEMENTATION_VERSION_NAME,
        &[],
    )
    .unwrap();
    assert!(is_associate_accepted(&ident).unwrap());
    let uid = IMPLEMENTATION_CLASS_UID.as_bytes();
    let mut item = vec![0x52, 0x00, 0x00, uid.len() as u8];
    item.extend_from_slice(uid);
    item.extend_from_slice(&[0x55, 0x00, 0x00, IMPLEMENTATION_VERSION_NAME.len() as u8]);
    item.extend_from_slice(IMPLEMENTATION_VERSION_NAME.as_bytes());
    assert!(
        ident.ends_with(&item),
        "0x52 then 0x55 close the user information item"
    );
    assert_eq!(ident.len(), plain.len() + item.len());
    // PDU length and user-information item length both cover the new items.
    assert_eq!(
        u32::from_be_bytes([ident[2], ident[3], ident[4], ident[5]]) as usize,
        ident.len() - 6
    );
    let ui = ident.len() - item.len() - 8 - 4;
    assert_eq!(ident[ui], 0x50);
    assert_eq!(
        u16::from_be_bytes([ident[ui + 2], ident[ui + 3]]) as usize,
        8 + item.len()
    );
}

// ── 7. Explicit VR Little Endian and JPEG Baseline (2026-12-12) ─────────────

/// One Explicit VR element (short or long header by VR).
fn xel(out: &mut Vec<u8>, group: u16, elem: u16, vr: &[u8; 2], value: &[u8]) {
    out.extend_from_slice(&group.to_le_bytes());
    out.extend_from_slice(&elem.to_le_bytes());
    out.extend_from_slice(vr);
    let odd = value.len() & 1;
    let len = value.len() + odd;
    if matches!(vr, b"OB" | b"OW" | b"SQ" | b"UN" | b"UT") {
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&(len as u32).to_le_bytes());
    } else {
        out.extend_from_slice(&(len as u16).to_le_bytes());
    }
    out.extend_from_slice(value);
    if odd == 1 {
        out.push(if vr == b"UI" || vr == b"OB" { 0 } else { b' ' });
    }
}

/// `head()` in Explicit VR, with a long-VR element and an undefined-length
/// sequence (holding an item with an explicit element) in the way.
fn xhead(o: &Obj) -> Vec<u8> {
    let mut d = Vec::new();
    xel(&mut d, 0x0008, 0x0005, b"CS", b"ISO_IR 100");
    xel(&mut d, 0x0008, 0x0016, b"UI", SC.as_bytes());
    xel(&mut d, 0x0008, 0x0018, b"UI", o.inst.as_bytes());
    xel(&mut d, 0x0008, 0x0020, b"DA", o.date.as_bytes());
    xel(&mut d, 0x0008, 0x0030, b"TM", b"101500");
    xel(&mut d, 0x0008, 0x0050, b"SH", o.accession.as_bytes());
    xel(&mut d, 0x0008, 0x0060, b"CS", o.modality.as_bytes());
    // (0008,1140) Referenced Image Sequence, undefined length.
    d.extend_from_slice(&[
        0x08, 0x00, 0x40, 0x11, b'S', b'Q', 0, 0, 0xFF, 0xFF, 0xFF, 0xFF,
    ]);
    d.extend_from_slice(&[0xFE, 0xFF, 0x00, 0xE0, 0xFF, 0xFF, 0xFF, 0xFF]);
    xel(&mut d, 0x0008, 0x1150, b"UI", SC.as_bytes());
    xel(&mut d, 0x0008, 0x2111, b"UT", b"long VR inside an item");
    d.extend_from_slice(&[0xFE, 0xFF, 0x0D, 0xE0, 0, 0, 0, 0]);
    d.extend_from_slice(&[0xFE, 0xFF, 0xDD, 0xE0, 0, 0, 0, 0]);
    xel(&mut d, 0x0010, 0x0010, b"PN", o.patient_name.as_bytes());
    xel(&mut d, 0x0010, 0x0020, b"LO", o.patient_id.as_bytes());
    xel(&mut d, 0x0020, 0x000D, b"UI", o.study.as_bytes());
    xel(&mut d, 0x0020, 0x000E, b"UI", o.series.as_bytes());
    xel(&mut d, 0x0020, 0x0010, b"SH", b"S1");
    xel(&mut d, 0x0020, 0x0011, b"IS", b"2");
    xel(&mut d, 0x0020, 0x0013, b"IS", o.instance_number.as_bytes());
    d
}

fn ximage_attrs(i: &Img) -> Vec<u8> {
    let mut d = Vec::new();
    let us = |d: &mut Vec<u8>, e: u16, v: u16| xel(d, 0x0028, e, b"US", &v.to_le_bytes());
    us(&mut d, 0x0002, i.samples);
    xel(&mut d, 0x0028, 0x0004, b"CS", i.photometric);
    if let Some(p) = i.planar {
        us(&mut d, 0x0006, p);
    }
    us(&mut d, 0x0010, i.rows);
    us(&mut d, 0x0011, i.cols);
    us(&mut d, 0x0100, i.alloc);
    us(&mut d, 0x0101, i.stored);
    us(&mut d, 0x0102, i.high);
    us(&mut d, 0x0103, i.repr);
    d
}

fn xpart10(ts: &str, i: &Img, pixel_element: &[u8]) -> Vec<u8> {
    let o = Obj::default();
    let mut f = build_file_meta(SC, o.inst, ts).unwrap();
    f.extend_from_slice(&xhead(&o));
    f.extend_from_slice(&ximage_attrs(i));
    f.extend_from_slice(pixel_element);
    f
}

/// Encapsulated pixel data: empty offset table, the fragments, delimiter.
fn encapsulated(fragments: &[&[u8]]) -> Vec<u8> {
    let mut d = vec![
        0xE0, 0x7F, 0x10, 0x00, b'O', b'B', 0, 0, 0xFF, 0xFF, 0xFF, 0xFF,
    ];
    d.extend_from_slice(&[0xFE, 0xFF, 0x00, 0xE0, 0, 0, 0, 0]);
    for frag in fragments {
        d.extend_from_slice(&[0xFE, 0xFF, 0x00, 0xE0]);
        d.extend_from_slice(&(frag.len() as u32).to_le_bytes());
        d.extend_from_slice(frag);
    }
    d.extend_from_slice(&[0xFE, 0xFF, 0xDD, 0xE0, 0, 0, 0, 0]);
    d
}

#[test]
fn encodings_by_transfer_syntax() {
    assert_eq!(
        encoding_of(TS_IMPLICIT_VR_LE.as_bytes()),
        Some(Encoding::Implicit)
    );
    assert_eq!(
        encoding_of(TS_EXPLICIT_VR_LE.as_bytes()),
        Some(Encoding::Explicit)
    );
    assert_eq!(
        encoding_of(TS_JPEG_BASELINE.as_bytes()),
        Some(Encoding::Explicit)
    );
    // Everything the listener stores, JPEG-LS and JPEG 2000 included (kept,
    // never decoded), has an Explicit VR data set around its pixels.
    for kept in &dicom::STORAGE_SYNTAXES[1..] {
        assert_eq!(
            encoding_of(kept.as_bytes()),
            Some(Encoding::Explicit),
            "{kept}"
        );
    }
    // Explicit VR Big Endian, deflate.
    for other in ["1.2.840.10008.1.2.2", "1.2.840.10008.1.2.1.99"] {
        assert_eq!(encoding_of(other.as_bytes()), None, "{other}");
    }
}

#[test]
fn explicit_vr_scan_gives_the_same_keys_as_implicit() {
    let o = Obj::default();
    let implicit = scan_keys(&head(&o)[..], 0).unwrap();
    let explicit = scan_keys_enc(&xhead(&o)[..], 0, Encoding::Explicit).unwrap();
    for k in [
        Key::SopClassUid,
        Key::SopInstanceUid,
        Key::PatientId,
        Key::PatientName,
        Key::StudyInstanceUid,
        Key::SeriesInstanceUid,
        Key::StudyDate,
        Key::Modality,
        Key::AccessionNumber,
        Key::StudyId,
        Key::SeriesNumber,
        Key::InstanceNumber,
    ] {
        assert_eq!(explicit.get(k), implicit.get(k), "{k:?}");
        assert!(!explicit.get(k).is_empty(), "{k:?}");
    }
    assert_eq!(explicit.charset, implicit.charset);
}

#[test]
fn explicit_vr_damage_is_refused() {
    let good = xhead(&Obj::default());
    // A VR that is not two capital letters.
    let mut bad = good.clone();
    bad[4] = b'1';
    assert_eq!(
        scan_keys_enc(&bad[..], 0, Encoding::Explicit).unwrap_err(),
        FileError::Malformed
    );
    // Cut inside a 12-byte header and at every other offset: never a panic.
    for cut in 0..good.len() {
        let _ = scan_keys_enc(&good[..cut], 0, Encoding::Explicit);
        let _ = scan_keys(&good[..cut], 0);
    }
    // The wrong encoding finds no usable object (an error or no UIDs).
    let wrong = scan_keys(&good[..], 0);
    assert!(wrong.map_or(true, |k| k.get(Key::SopInstanceUid) != INST.as_bytes()));
}

#[test]
fn decodes_explicit_vr_native_pixels() {
    let px = [0u8, 10, 200, 255, 7, 9];
    let i = mono8(&px, 2, 3);
    let mut pixel = Vec::new();
    xel(&mut pixel, 0x7FE0, 0x0010, b"OW", &px);
    let img = decode_image(&xpart10(TS_EXPLICIT_VR_LE, &i, &pixel)).unwrap();
    assert_eq!(
        (img.width, img.height, img.channels, img.bits),
        (3, 2, 1, 8)
    );
    assert_eq!(img.pixels, px);
    // The implicit object decodes to the same image.
    assert_eq!(img, decode_image(&part10(&Obj::default(), &i)).unwrap());
}

#[test]
fn decodes_jpeg_baseline_through_the_callers_decoder() {
    let frags: [&[u8]; 2] = [b"\xFF\xD8first-", b"second\xFF\xD9"];
    let i = mono8(&[], 2, 3);
    let file = xpart10(TS_JPEG_BASELINE, &i, &encapsulated(&frags));
    // A stand-in decoder: checks it was handed the joined fragments and
    // answers a 3x2 picture with R = G = B.
    let gray = [1u8, 2, 3, 4, 5, 250];
    let rgb: Vec<u8> = gray.iter().flat_map(|&g| [g, g, g]).collect();
    let dec = |s: &[u8]| {
        assert_eq!(s, b"\xFF\xD8first-second\xFF\xD9");
        Some((rgb.clone(), 3usize, 2usize))
    };
    let img = decode_image_with(&file, Some(&dec)).unwrap();
    assert_eq!(
        (img.width, img.height, img.channels, img.bits),
        (3, 2, 1, 8)
    );
    assert_eq!(img.pixels, gray);

    let mut inv = mono8(&[], 2, 3);
    inv.photometric = b"MONOCHROME1";
    let img = decode_image_with(
        &xpart10(TS_JPEG_BASELINE, &inv, &encapsulated(&frags)),
        Some(&dec),
    )
    .unwrap();
    assert_eq!(img.pixels, [254, 253, 252, 251, 250, 5]);

    let mut colour = mono8(&[], 2, 3);
    colour.samples = 3;
    colour.photometric = b"YBR_FULL_422";
    let img = decode_image_with(
        &xpart10(TS_JPEG_BASELINE, &colour, &encapsulated(&frags)),
        Some(&dec),
    )
    .unwrap();
    assert_eq!((img.channels, img.pixels.len()), (3, 18));
}

/// The kernel's own decoder on a real 48x48 JPEG: whole or refused, never a
/// picture that is black where the data ended (2026-12-29).
#[test]
fn a_cut_jpeg_is_refused() {
    const WHOLE: &[u8] = include_bytes!("fixtures/pdf/restart.jpg");
    let dec = |s: &[u8]| jpeg::decode_whole(s, 1 << 24).ok();
    let mut i = mono8(&[], 48, 48);
    i.samples = 3;
    i.photometric = b"YBR_FULL_422";
    let read = |s: &[u8]| {
        let file = xpart10(TS_JPEG_BASELINE, &i, &encapsulated(&[s]));
        decode_image_with(&file, Some(&dec))
    };
    let img = read(WHOLE).unwrap();
    assert_eq!((img.width, img.height, img.pixels.len()), (48, 48, 6912));

    let scan = WHOLE.windows(2).position(|b| b == [0xff, 0xda]).unwrap();
    for end in (scan + 14..WHOLE.len() - 24).step_by(6) {
        let mut cut = WHOLE[..end].to_vec();
        assert_eq!(read(&cut).unwrap_err().code(), "DC12", "cut at {end}");
        // Also when somebody closed the cut stream properly.
        cut.extend([0xff, 0xd9]);
        assert_eq!(read(&cut).unwrap_err().code(), "DC12", "closed at {end}");
    }
}

#[test]
fn jpeg_baseline_refusals() {
    let frags: [&[u8]; 1] = [b"\xFF\xD8x\xFF\xD9"];
    let i = mono8(&[], 2, 3);
    let file = xpart10(TS_JPEG_BASELINE, &i, &encapsulated(&frags));
    let ok = |_: &[u8]| Some((vec![0u8; 18], 3usize, 2usize));
    let code = |f: &[u8], d: Option<JpegDecoder<'_>>| decode_image_with(f, d).unwrap_err().code();

    // No decoder (the plain entry): the syntax is not one it decodes.
    assert_eq!(decode_image(&file).unwrap_err().code(), "DC02");
    // The stream does not decode, or is another size than Rows x Columns.
    let fails = |_: &[u8]| None;
    assert_eq!(code(&file, Some(&fails)), "DC12");
    let other_size = |_: &[u8]| Some((vec![0u8; 12], 2usize, 2usize));
    assert_eq!(code(&file, Some(&other_size)), "DC12");
    // RGB-in-JPEG has no colour transform; the decoder would apply one.
    let mut rgb = mono8(&[], 2, 3);
    rgb.samples = 3;
    rgb.photometric = b"RGB";
    assert_eq!(
        code(
            &xpart10(TS_JPEG_BASELINE, &rgb, &encapsulated(&frags)),
            Some(&ok)
        ),
        "DC05"
    );
    // 12-bit JPEG is not baseline.
    let mut deep = mono8(&[], 2, 3);
    deep.alloc = 16;
    deep.stored = 12;
    deep.high = 11;
    assert_eq!(
        code(
            &xpart10(TS_JPEG_BASELINE, &deep, &encapsulated(&frags)),
            Some(&ok)
        ),
        "DC06"
    );
    // Native pixel data under the compressed syntax.
    let mut native = Vec::new();
    xel(&mut native, 0x7FE0, 0x0010, b"OB", &[0u8; 6]);
    assert_eq!(
        code(&xpart10(TS_JPEG_BASELINE, &i, &native), Some(&ok)),
        "DC09"
    );
    // No fragment after the offset table; fragments cut short.
    assert_eq!(
        code(
            &xpart10(TS_JPEG_BASELINE, &i, &encapsulated(&[])),
            Some(&ok)
        ),
        "DC09"
    );
    for cut in 1..20 {
        let short = &file[..file.len() - cut];
        assert!(decode_image_with(short, Some(&ok)).is_err(), "cut {cut}");
    }
    // Encapsulated pixel data under an uncompressed syntax stays refused.
    assert_eq!(
        code(
            &xpart10(TS_EXPLICIT_VR_LE, &i, &encapsulated(&frags)),
            Some(&ok)
        ),
        "DC09"
    );
}

#[test]
fn storage_negotiates_its_transfer_syntaxes() {
    use dicom::*;
    let pc = |ts: &[&str]| ParsedPresContext {
        id: 1,
        abstract_syntax: SOP_SECONDARY_CAPTURE.into(),
        transfer_syntaxes: ts.iter().map(|t| (*t).into()).collect(),
    };
    let pick = |ts: &[&str]| negotiate_pres_context(&pc(ts));
    // Implicit VR wins whenever it is offered, whatever the order.
    assert_eq!(
        pick(&[TS_JPEG_BASELINE, TS_EXPLICIT_VR_LE, TS_IMPLICIT_VR_LE]),
        (PC_ACCEPTANCE, Some(TS_IMPLICIT_VR_LE))
    );
    assert_eq!(
        pick(&[TS_JPEG_BASELINE, TS_EXPLICIT_VR_LE]),
        (PC_ACCEPTANCE, Some(TS_EXPLICIT_VR_LE))
    );
    assert_eq!(
        pick(&[TS_JPEG_BASELINE]),
        (PC_ACCEPTANCE, Some(TS_JPEG_BASELINE))
    );
    // The lossless compressed syntaxes are taken since 2026-12-13.
    // JPEG-LS and JPEG 2000 since 2026-12-23 (kept, not decoded).
    for taken in &STORAGE_SYNTAXES[3..] {
        let taken = *taken;
        assert_eq!(pick(&[taken]), (PC_ACCEPTANCE, Some(taken)), "{taken}");
    }
    // Big endian, deflated, MPEG-4.
    for refused in [
        "1.2.840.10008.1.2.2",
        "1.2.840.10008.1.2.1.99",
        "1.2.840.10008.1.2.4.102",
    ] {
        assert_eq!(
            pick(&[refused]),
            (PC_TRANSFER_SYNTAXES_NOT_SUPPORTED, None),
            "{refused}"
        );
    }
}

// ── RLE Lossless and lossless JPEG (2026-12-13) ─────────────────────────────
// Files written by GDCM (tests/fixtures/dicom/make_fixtures.py), so the
// decoders are held to an implementation that shares no code with them.

macro_rules! fixture {
    ($name:literal) => {
        include_bytes!(concat!("fixtures/dicom/", $name)).as_slice()
    };
}

#[test]
fn rle_and_lossless_jpeg_decode_to_the_original_samples() {
    let cases: [(&str, &[u8], &[u8], u8, u8, u8); 9] = [
        (
            "gray8 rle",
            fixture!("gray8.rle.dcm"),
            fixture!("gray8.raw"),
            1,
            8,
            8,
        ),
        (
            "gray8 jll",
            fixture!("gray8.jll.dcm"),
            fixture!("gray8.raw"),
            1,
            8,
            8,
        ),
        (
            "gray8 sv1",
            fixture!("gray8.jsv1.dcm"),
            fixture!("gray8.raw"),
            1,
            8,
            8,
        ),
        (
            "gray16 rle",
            fixture!("gray16.rle.dcm"),
            fixture!("gray16.raw"),
            1,
            16,
            12,
        ),
        (
            "gray16 jll",
            fixture!("gray16.jll.dcm"),
            fixture!("gray16.raw"),
            1,
            16,
            12,
        ),
        (
            "gray16 sv1",
            fixture!("gray16.jsv1.dcm"),
            fixture!("gray16.raw"),
            1,
            16,
            12,
        ),
        (
            "rgb8 rle",
            fixture!("rgb8.rle.dcm"),
            fixture!("rgb8.raw"),
            3,
            8,
            8,
        ),
        (
            "rgb8 jll",
            fixture!("rgb8.jll.dcm"),
            fixture!("rgb8.raw"),
            3,
            8,
            8,
        ),
        (
            "rgb8 sv1",
            fixture!("rgb8.jsv1.dcm"),
            fixture!("rgb8.raw"),
            3,
            8,
            8,
        ),
    ];
    for (name, file, raw, channels, bits, stored) in cases {
        let img = decode_image(file).unwrap_or_else(|e| panic!("{name}: {}", e.code()));
        assert_eq!((img.width, img.height), (24, 17), "{name}");
        assert_eq!(
            (img.channels, img.bits, img.bits_stored),
            (channels, bits, stored),
            "{name}"
        );
        assert_eq!(img.pixels, raw, "{name}");
    }
}

#[test]
fn damaged_compressed_frames_are_refused_not_guessed() {
    for (name, file) in [
        ("rle", fixture!("gray16.rle.dcm")),
        ("jll", fixture!("gray16.jll.dcm")),
        ("rgb", fixture!("rgb8.jll.dcm")),
    ] {
        // Every single-byte change in the last 400 bytes (the pixel data)
        // either still decodes to a full-size picture or is refused; it
        // never panics and never returns a short one.
        let start = file.len().saturating_sub(400);
        for at in start..file.len() {
            for flip in [0x01u8, 0x80, 0xFF] {
                let mut f = file.to_vec();
                f[at] ^= flip;
                if let Ok(img) = decode_image(&f) {
                    let n = usize::from(img.width) * usize::from(img.height);
                    assert_eq!(
                        img.pixels.len(),
                        n * usize::from(img.channels) * usize::from(img.bits / 8),
                        "{name} @{at}"
                    );
                }
            }
        }
        // Cut short anywhere: refused.
        for cut in [
            file.len() - 1,
            file.len() - 9,
            file.len() - 60,
            file.len() - 200,
        ] {
            assert!(decode_image(&file[..cut]).is_err(), "{name} cut {cut}");
        }
    }
}

// ── Reserved share of the volume (2026-12-22) ───────────────────────────────

const MIB: usize = 1024 * 1024;

#[test]
fn the_last_sixteenth_of_the_file_table_is_never_given_to_a_sender() {
    // EFS2 holds 4096 files; 256 stay free for logs and the audit chain.
    let room = |files, new_file| store_has_room(1, new_file, (files, 4096, 0, 1024 * MIB));
    assert!(room(0, true));
    assert!(room(3839, true), "the 3840th file is the last one");
    assert!(!room(3840, true));
    assert!(!room(4096, true));
    // More bytes for a file that already exists need no file.
    assert!(room(3840, false));
    assert!(room(4096, false));
}

#[test]
fn the_last_sixteenth_of_the_data_area_is_never_given_to_a_sender() {
    let room = |n, used| store_has_room(n, true, (0, 4096, used, 64 * MIB));
    assert!(room(60 * MIB, 0));
    assert!(!room(60 * MIB + 1, 0));
    // One byte takes a whole unit.
    assert!(room(1, 60 * MIB - STORE_UNIT));
    assert!(!room(1, 60 * MIB - STORE_UNIT + 1));
    assert!(!room(1, 64 * MIB));
    // Numbers that cannot be true refuse, they do not wrap.
    assert!(!room(1, usize::MAX));
    assert!(!room(usize::MAX, 0));
    assert!(!store_has_room(1, true, (0, 0, 0, 0)));
}

/// The same for the formats this leaf decodes: the file is intact, only the
/// picture data inside it ends early.
#[test]
fn a_cut_lossless_or_rle_frame_is_refused() {
    for (name, file) in [
        ("rle 8", fixture!("gray8.rle.dcm")),
        ("rle 16", fixture!("gray16.rle.dcm")),
        ("rle rgb", fixture!("rgb8.rle.dcm")),
        ("jll 8", fixture!("gray8.jll.dcm")),
        ("sv1 16", fixture!("gray16.jsv1.dcm")),
        ("jll rgb", fixture!("rgb8.jll.dcm")),
    ] {
        let item = [0xfe, 0xff, 0x00, 0xe0];
        let at = file.windows(4).rposition(|b| b == item).unwrap();
        let len = u32::from_le_bytes(file[at + 4..at + 8].try_into().unwrap()) as usize;
        let (head, data) = (&file[..at], &file[at + 8..at + 8 + len]);
        let rest = &file[at + 8 + len..];
        let with = |d: &[u8]| {
            let size = (d.len() as u32).to_le_bytes();
            decode_image(&[head, &item[..], &size[..], d, rest].concat())
        };
        assert!(with(data).is_ok(), "{name}");
        for cut in [16, 40, len / 4 & !1, len / 2 & !1] {
            let got = with(&data[..len - cut]);
            assert_eq!(got.unwrap_err().code(), "DC12", "{name} less {cut}");
            let mut closed = data[..len - cut].to_vec();
            closed.extend([0xff, 0xd9]);
            assert!(with(&closed).is_err(), "{name} less {cut}, closed");
        }
    }
}

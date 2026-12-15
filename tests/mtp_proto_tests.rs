//! Host tests for `src/kernel/mtp_proto.rs` (2026-11-16, USB MTP recording
//! export plan 2 Task 2).  The responder is the whole PC-facing surface of
//! the export: these tests pin the read-only rule (every write op refused),
//! the "no byte, handle or name before sign-in" rule, and that malformed
//! containers never panic.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/mtp_proto.rs"]
mod mtp_proto;

use mtp_proto::*;

struct FakeStore {
    visible: bool,
    objects: Vec<(u32, ObjectMeta)>,
}

impl ExportStore for FakeStore {
    fn visible(&mut self) -> bool {
        self.visible
    }
    fn handles(&mut self) -> Vec<u32> {
        self.objects.iter().map(|o| o.0).collect()
    }
    fn meta(&mut self, handle: u32) -> Option<ObjectMeta> {
        self.objects
            .iter()
            .find(|o| o.0 == handle)
            .map(|o| o.1.clone())
    }
}

fn store(visible: bool) -> FakeStore {
    FakeStore {
        visible,
        objects: vec![
            (
                1,
                ObjectMeta {
                    name: "scan1.zip".into(),
                    size: 1000,
                    modified_unix: 1_763_000_000,
                },
            ),
            (
                2,
                ObjectMeta {
                    name: "scan2.zip".into(),
                    size: 10,
                    modified_unix: 0,
                },
            ),
        ],
    }
}

fn cmd(code: u16, tid: u32, params: &[u32]) -> Vec<u8> {
    let len = 12 + 4 * params.len() as u32;
    let mut v = Vec::new();
    v.extend_from_slice(&len.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&code.to_le_bytes());
    v.extend_from_slice(&tid.to_le_bytes());
    for p in params {
        v.extend_from_slice(&p.to_le_bytes());
    }
    v
}

fn rc(r: &Reply) -> u16 {
    u16::from_le_bytes([r.response[6], r.response[7]])
}

fn resp_param(r: &Reply, i: usize) -> u32 {
    let o = 12 + 4 * i;
    u32::from_le_bytes(r.response[o..o + 4].try_into().unwrap())
}

fn bytes(r: &Reply) -> &[u8] {
    match &r.data {
        DataPhase::Bytes(b) => b,
        _ => panic!("expected a byte data phase"),
    }
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

/// Skip an MTP string (u8 char count incl. NUL, then UTF-16LE).
fn skip_str(b: &[u8], o: usize) -> usize {
    o + 1 + 2 * b[o] as usize
}

fn read_str(b: &[u8], o: usize) -> String {
    let n = b[o] as usize;
    let units: Vec<u16> = (0..n.saturating_sub(1))
        .map(|i| u16_at(b, o + 1 + 2 * i))
        .collect();
    String::from_utf16(&units).unwrap()
}

fn responder() -> Responder {
    Responder::new("NexusAI Recordings", "0.7.0", "TEST0001")
}

fn opened(st: &mut FakeStore) -> Responder {
    let mut r = responder();
    assert_eq!(rc(&r.handle(&cmd(OP_OPEN_SESSION, 0, &[1]), st)), RC_OK);
    r
}

#[test]
fn parse_roundtrip() {
    let c = parse(&cmd(OP_GET_OBJECT, 7, &[3, 4])).unwrap();
    assert_eq!(
        (c.kind, c.code, c.tid, c.params),
        (1, OP_GET_OBJECT, 7, vec![3, 4])
    );
}

#[test]
fn short_container_rejected() {
    assert_eq!(parse(&[0u8; 11]).unwrap_err(), ParseError::Short);
}

#[test]
fn length_field_mismatch_rejected() {
    let mut c = cmd(OP_GET_OBJECT, 1, &[1]);
    c[0] = 20;
    assert_eq!(parse(&c).unwrap_err(), ParseError::BadLength);
    let mut c = cmd(OP_GET_OBJECT, 1, &[1]);
    c.push(0); // not a multiple of 4 past the header
    c[0] = 17;
    assert_eq!(parse(&c).unwrap_err(), ParseError::BadLength);
}

#[test]
fn six_params_rejected() {
    assert_eq!(
        parse(&cmd(OP_GET_OBJECT, 1, &[1, 2, 3, 4, 5, 6])).unwrap_err(),
        ParseError::TooManyParams
    );
}

#[test]
fn non_command_kind_general_error() {
    let mut c = cmd(OP_GET_DEVICE_INFO, 5, &[]);
    c[4] = 3; // a response container sent to the responder
    let r = responder().handle(&c, &mut store(true));
    assert_eq!(rc(&r), RC_GENERAL_ERROR);
    assert!(matches!(r.data, DataPhase::None));
}

/// The data phase a PC sends after `SendObjectInfo` / `SendObject` is
/// swallowed: the refusal was already the response to that transaction, a
/// second response would desynchronise the PC's transaction state.
#[test]
fn unsolicited_data_container_swallowed() {
    let mut st = store(true);
    let mut r = opened(&mut st);
    let refused = r.handle(&cmd(OP_SEND_OBJECT_INFO, 4, &[STORAGE_ID, 0]), &mut st);
    assert_eq!(rc(&refused), RC_OPERATION_NOT_SUPPORTED);
    let mut data = vec![0u8; 12 + 7];
    data[..4].copy_from_slice(&19u32.to_le_bytes());
    data[4] = 2;
    data[6..8].copy_from_slice(&OP_SEND_OBJECT_INFO.to_le_bytes());
    data[8..12].copy_from_slice(&4u32.to_le_bytes());
    let r2 = r.handle(&data, &mut st);
    assert!(r2.response.is_empty());
    assert!(matches!(r2.data, DataPhase::None));
}

#[test]
fn get_device_info_without_session() {
    let r = responder().handle(&cmd(OP_GET_DEVICE_INFO, 1, &[]), &mut store(false));
    assert_eq!(rc(&r), RC_OK);
    let b = bytes(&r);
    assert_eq!(u16_at(b, 0), 100);
    assert_eq!(u32_at(b, 2), 6);
    assert_eq!(read_str(b, 8), "microsoft.com: 1.0;");
}

fn device_info_ops(b: &[u8]) -> Vec<u16> {
    let o = skip_str(b, 8) + 2; // + functional mode
    let n = u32_at(b, o) as usize;
    (0..n).map(|i| u16_at(b, o + 4 + 2 * i)).collect()
}

#[test]
fn device_info_does_not_advertise_write_ops() {
    let r = responder().handle(&cmd(OP_GET_DEVICE_INFO, 1, &[]), &mut store(true));
    let ops = device_info_ops(bytes(&r));
    assert!(ops.contains(&OP_GET_OBJECT));
    assert!(ops.contains(&OP_GET_PARTIAL_OBJECT));
    for w in WRITE_OPS {
        assert!(!ops.contains(w), "advertised write op {w:#06x}");
    }
}

#[test]
fn ops_before_open_session_refused() {
    let mut st = store(true);
    let mut r = responder();
    assert_eq!(
        rc(&r.handle(&cmd(OP_GET_STORAGE_IDS, 1, &[]), &mut st)),
        RC_SESSION_NOT_OPEN
    );
    let g = r.handle(&cmd(OP_GET_OBJECT, 2, &[1]), &mut st);
    assert_eq!(rc(&g), RC_SESSION_NOT_OPEN);
    assert!(matches!(g.data, DataPhase::None));
}

#[test]
fn open_session_twice_already_open() {
    let mut st = store(true);
    let mut r = opened(&mut st);
    let again = r.handle(&cmd(OP_OPEN_SESSION, 0, &[1]), &mut st);
    assert_eq!(rc(&again), RC_SESSION_ALREADY_OPEN);
    assert_eq!(resp_param(&again, 0), 1);
    assert_eq!(
        rc(&r.handle(&cmd(OP_CLOSE_SESSION, 1, &[]), &mut st)),
        RC_OK
    );
    assert!(!r.session_open());
}

#[test]
fn open_session_zero_invalid() {
    let r = responder().handle(&cmd(OP_OPEN_SESSION, 0, &[0]), &mut store(true));
    assert_eq!(rc(&r), RC_INVALID_PARAMETER);
}

#[test]
fn every_write_op_refused() {
    assert_eq!(WRITE_OPS.len(), 9);
    for &w in WRITE_OPS {
        let mut st = store(true);
        let r = responder().handle(&cmd(w, 1, &[1, 0, 0]), &mut st);
        assert_eq!(
            rc(&r),
            RC_OPERATION_NOT_SUPPORTED,
            "{w:#06x} before session"
        );
        let mut o = opened(&mut st);
        let r = o.handle(&cmd(w, 2, &[1, 0, 0]), &mut st);
        assert_eq!(rc(&r), RC_OPERATION_NOT_SUPPORTED, "{w:#06x} in session");
        assert!(matches!(r.data, DataPhase::None));
    }
}

#[test]
fn no_storage_until_visible() {
    let mut st = store(false);
    let mut r = opened(&mut st);
    let ids = r.handle(&cmd(OP_GET_STORAGE_IDS, 1, &[]), &mut st);
    assert_eq!(rc(&ids), RC_OK);
    assert_eq!(bytes(&ids), &0u32.to_le_bytes());
    assert_eq!(
        rc(&r.handle(&cmd(OP_GET_STORAGE_INFO, 2, &[STORAGE_ID]), &mut st)),
        RC_INVALID_STORAGE_ID
    );
    assert_eq!(
        rc(&r.handle(&cmd(OP_GET_OBJECT_HANDLES, 3, &[STORAGE_ID, 0, 0]), &mut st)),
        RC_INVALID_STORAGE_ID
    );
    for op in [OP_GET_OBJECT_INFO, OP_GET_OBJECT] {
        let g = r.handle(&cmd(op, 4, &[1]), &mut st);
        assert_eq!(rc(&g), RC_INVALID_OBJECT_HANDLE);
        assert!(!matches!(g.data, DataPhase::Object { .. }));
    }
    let p = r.handle(&cmd(OP_GET_PARTIAL_OBJECT, 5, &[1, 0, 10]), &mut st);
    assert_eq!(rc(&p), RC_INVALID_OBJECT_HANDLE);
    let pl = r.handle(
        &cmd(
            OP_GET_OBJECT_PROP_LIST,
            6,
            &[0xFFFF_FFFF, 0, 0xFFFF_FFFF, 0, 0],
        ),
        &mut st,
    );
    assert_ne!(rc(&pl), RC_OK);
}

#[test]
fn storage_info_read_only_without_deletion() {
    let mut st = store(true);
    let mut r = opened(&mut st);
    let ids = r.handle(&cmd(OP_GET_STORAGE_IDS, 1, &[]), &mut st);
    assert_eq!(bytes(&ids), &[1, 0, 0, 0, 0x01, 0x00, 0x01, 0x00]);
    let si = r.handle(&cmd(OP_GET_STORAGE_INFO, 2, &[STORAGE_ID]), &mut st);
    assert_eq!(rc(&si), RC_OK);
    let b = bytes(&si);
    assert_eq!(u16_at(b, 4), 0x0001, "access capability");
    // type, fs type, access, max cap u64, free u64, free objects u32
    assert_eq!(read_str(b, 26), "Recordings");
}

#[test]
fn object_handles_flat_root() {
    let mut st = store(true);
    let mut r = opened(&mut st);
    let h = r.handle(
        &cmd(OP_GET_OBJECT_HANDLES, 1, &[0xFFFF_FFFF, 0, 0xFFFF_FFFF]),
        &mut st,
    );
    assert_eq!(bytes(&h), &[2, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0]);
    let sub = r.handle(&cmd(OP_GET_OBJECT_HANDLES, 2, &[STORAGE_ID, 0, 1]), &mut st);
    assert_eq!(bytes(&sub), &0u32.to_le_bytes());
    let n = r.handle(&cmd(OP_GET_NUM_OBJECTS, 3, &[STORAGE_ID, 0, 0]), &mut st);
    assert_eq!(resp_param(&n, 0), 2);
}

#[test]
fn get_object_maps_to_object_read() {
    let mut st = store(true);
    let mut r = opened(&mut st);
    let g = r.handle(&cmd(OP_GET_OBJECT, 9, &[1]), &mut st);
    assert_eq!(rc(&g), RC_OK);
    assert!(matches!(
        g.data,
        DataPhase::Object {
            handle: 1,
            offset: 0,
            len: 1000
        }
    ));
}

#[test]
fn partial_object_clamps_to_size() {
    let mut st = store(true);
    let mut r = opened(&mut st);
    let g = r.handle(&cmd(OP_GET_PARTIAL_OBJECT, 1, &[1, 900, 4096]), &mut st);
    assert_eq!(rc(&g), RC_OK);
    assert!(matches!(
        g.data,
        DataPhase::Object {
            handle: 1,
            offset: 900,
            len: 100
        }
    ));
    assert_eq!(resp_param(&g, 0), 100);
    let end = r.handle(&cmd(OP_GET_PARTIAL_OBJECT, 2, &[1, 1000, 10]), &mut st);
    assert_eq!(rc(&end), RC_OK);
    assert_eq!(resp_param(&end, 0), 0);
}

#[test]
fn partial_object_offset_past_end_invalid() {
    let mut st = store(true);
    let mut r = opened(&mut st);
    let g = r.handle(&cmd(OP_GET_PARTIAL_OBJECT, 1, &[1, 1001, 10]), &mut st);
    assert_eq!(rc(&g), RC_INVALID_PARAMETER);
    assert!(matches!(g.data, DataPhase::None));
}

#[test]
fn removed_object_invalid_handle() {
    let mut st = store(true);
    let mut r = opened(&mut st);
    st.objects.retain(|o| o.0 != 1);
    for op in [OP_GET_OBJECT_INFO, OP_GET_OBJECT] {
        assert_eq!(
            rc(&r.handle(&cmd(op, 1, &[1]), &mut st)),
            RC_INVALID_OBJECT_HANDLE
        );
    }
}

#[test]
fn object_info_filename_utf16() {
    let mut st = store(true);
    let mut r = opened(&mut st);
    let i = r.handle(&cmd(OP_GET_OBJECT_INFO, 1, &[1]), &mut st);
    assert_eq!(rc(&i), RC_OK);
    let b = bytes(&i);
    assert_eq!(u32_at(b, 0), STORAGE_ID);
    assert_eq!(u16_at(b, 4), 0x3000);
    assert_eq!(u16_at(b, 6), 0x0001, "protection: read-only");
    assert_eq!(u32_at(b, 8), 1000);
    // ObjectInfo fixed part is 52 bytes; filename follows.
    assert_eq!(b[52], 10, "9 chars + NUL");
    assert_eq!(read_str(b, 52), "scan1.zip");
    let created = skip_str(b, 52);
    assert_eq!(read_str(b, created), "20251113T021320");
}

#[test]
fn prop_list_all_props_for_one_object() {
    let mut st = store(true);
    let mut r = opened(&mut st);
    let p = r.handle(
        &cmd(OP_GET_OBJECT_PROP_LIST, 1, &[1, 0, 0xFFFF_FFFF, 0, 0]),
        &mut st,
    );
    assert_eq!(rc(&p), RC_OK);
    assert_eq!(u32_at(bytes(&p), 0), 9);
    let all = r.handle(
        &cmd(
            OP_GET_OBJECT_PROP_LIST,
            2,
            &[0xFFFF_FFFF, 0, 0xFFFF_FFFF, 0, 0],
        ),
        &mut st,
    );
    assert_eq!(u32_at(bytes(&all), 0), 18);
    let one = r.handle(
        &cmd(OP_GET_OBJECT_PROP_LIST, 3, &[1, 0, 0xDC07, 0, 0]),
        &mut st,
    );
    let b = bytes(&one);
    assert_eq!(u32_at(b, 0), 1);
    assert_eq!(
        (u32_at(b, 4), u16_at(b, 8), u16_at(b, 10)),
        (1, 0xDC07, 0xFFFF)
    );
    assert_eq!(read_str(b, 12), "scan1.zip");
}

#[test]
fn prop_list_group_code_unsupported() {
    let mut st = store(true);
    let mut r = opened(&mut st);
    let p = r.handle(&cmd(OP_GET_OBJECT_PROP_LIST, 1, &[1, 0, 0, 1, 0]), &mut st);
    assert_eq!(rc(&p), RC_SPEC_BY_GROUP_UNSUPPORTED);
}

#[test]
fn object_prop_value_size_and_unknown_prop() {
    let mut st = store(true);
    let mut r = opened(&mut st);
    let v = r.handle(&cmd(OP_GET_OBJECT_PROP_VALUE, 1, &[1, 0xDC04]), &mut st);
    assert_eq!(bytes(&v), &1000u64.to_le_bytes());
    let bad = r.handle(&cmd(OP_GET_OBJECT_PROP_VALUE, 2, &[1, 0xDC99]), &mut st);
    assert_eq!(rc(&bad), RC_INVALID_OBJECT_PROP_CODE);
    let sup = r.handle(&cmd(OP_GET_OBJECT_PROPS_SUPPORTED, 3, &[0x3000]), &mut st);
    assert_eq!(u32_at(bytes(&sup), 0), 9);
    let desc = r.handle(&cmd(OP_GET_OBJECT_PROP_DESC, 4, &[0xDC04, 0x3000]), &mut st);
    let b = bytes(&desc);
    assert_eq!((u16_at(b, 0), u16_at(b, 2), b[4]), (0xDC04, 0x0008, 0));
}

#[test]
fn friendly_name_device_prop() {
    let mut st = store(true);
    let mut r = opened(&mut st);
    let v = r.handle(&cmd(OP_GET_DEVICE_PROP_VALUE, 1, &[0xD402]), &mut st);
    assert_eq!(read_str(bytes(&v), 0), "NexusAI Recordings");
    let d = r.handle(&cmd(OP_GET_DEVICE_PROP_DESC, 2, &[0xD402]), &mut st);
    assert_eq!(rc(&d), RC_OK);
    assert_eq!(u16_at(bytes(&d), 2), 0xFFFF);
    let other = r.handle(&cmd(OP_GET_DEVICE_PROP_VALUE, 3, &[0x5001]), &mut st);
    assert_eq!(rc(&other), RC_DEVICE_PROP_NOT_SUPPORTED);
}

#[test]
fn unknown_op_not_supported() {
    let mut st = store(true);
    let mut r = opened(&mut st);
    assert_eq!(
        rc(&r.handle(&cmd(0x9999, 1, &[]), &mut st)),
        RC_OPERATION_NOT_SUPPORTED
    );
}

#[test]
fn data_header_large_object_uses_ffffffff() {
    let h = data_header(OP_GET_OBJECT, 3, 100);
    assert_eq!(u32_at(&h, 0), 112);
    assert_eq!(
        (u16_at(&h, 4), u16_at(&h, 6), u32_at(&h, 8)),
        (2, OP_GET_OBJECT, 3)
    );
    let big = data_header(OP_GET_OBJECT, 3, u64::from(u32::MAX));
    assert_eq!(u32_at(&big, 0), 0xFFFF_FFFF);
}

#[test]
fn response_echoes_tid() {
    let mut st = store(true);
    let mut r = opened(&mut st);
    let g = r.handle(&cmd(OP_GET_STORAGE_IDS, 0xABCD, &[]), &mut st);
    assert_eq!(u16_at(&g.response, 4), 3, "response container");
    assert_eq!(u32_at(&g.response, 8), 0xABCD);
}

#[test]
fn random_containers_never_panic() {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as u32
    };
    let mut st = store(true);
    let mut r = responder();
    for _ in 0..20_000 {
        let n = (next() % 64) as usize;
        let mut b: Vec<u8> = (0..n).map(|_| next() as u8).collect();
        if n >= 12 && next() % 2 == 0 {
            // Make it structurally plausible so the op dispatch is reached.
            let len = (n - (n - 12) % 4) as u32;
            b.truncate(len as usize);
            b[..4].copy_from_slice(&len.to_le_bytes());
            b[4] = 1;
            b[5] = 0;
            let ops = [
                0x1001u16, 0x1002, 0x1004, 0x1005, 0x1007, 0x1008, 0x1009, 0x101B, 0x9805,
            ];
            let op = ops[(next() as usize) % ops.len()];
            b[6..8].copy_from_slice(&op.to_le_bytes());
        }
        let _ = r.handle(&b, &mut st);
    }
}

#[test]
fn encode_event_store_added() {
    let e = encode_event(EV_STORE_ADDED, &[STORAGE_ID]);
    assert_eq!(e.len(), 16);
    assert_eq!(u32::from_le_bytes([e[0], e[1], e[2], e[3]]), 16);
    assert_eq!(u16::from_le_bytes([e[4], e[5]]), 4);
    assert_eq!(u16::from_le_bytes([e[6], e[7]]), 0x4004);
    assert_eq!(u32::from_le_bytes([e[8], e[9], e[10], e[11]]), 0);
    assert_eq!(
        u32::from_le_bytes([e[12], e[13], e[14], e[15]]),
        0x0001_0001
    );
    let r = encode_event(EV_STORE_REMOVED, &[STORAGE_ID]);
    assert_eq!(u16::from_le_bytes([r[6], r[7]]), 0x4005);
}

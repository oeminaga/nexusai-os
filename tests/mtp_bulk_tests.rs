//! Host tests for `src/kernel/mtp_bulk.rs` (2026-11-16, USB MTP plan 3
//! Task 4): the bulk-OUT container assembler and the ZLP rule.  A wrong
//! answer here desyncs the PC's command stream (every later command is
//! misread) or hangs its read of an object whose length is a multiple of
//! the packet size.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/mtp_bulk.rs"]
mod mtp_bulk;

use mtp_bulk::*;

const MPS: usize = 512;

/// A container of `len` bytes: length field, type, code, tid, then a
/// position pattern so reassembly order is checked too.
fn container(len: u32, kind: u16) -> Vec<u8> {
    let mut v: Vec<u8> = (0..len as usize).map(|i| (i % 251) as u8).collect();
    v[..4].copy_from_slice(&len.to_le_bytes());
    v[4..6].copy_from_slice(&kind.to_le_bytes());
    v[6..8].copy_from_slice(&0x1001u16.to_le_bytes());
    v[8..12].copy_from_slice(&7u32.to_le_bytes());
    v
}

fn is_container(r: Result<Option<Out>, BulkError>, want: &[u8]) -> bool {
    matches!(r, Ok(Some(Out::Container(ref c))) if c.as_slice() == want)
}

#[test]
fn single_packet_command() {
    let mut a = OutAssembler::new();
    let c = container(16, 1);
    assert!(is_container(a.push(&c, MPS), &c));
}

#[test]
fn container_split_across_packets() {
    let mut a = OutAssembler::new();
    let c = container(1100, 2);
    assert!(matches!(a.push(&c[..512], MPS), Ok(None)));
    assert!(matches!(a.push(&c[512..1024], MPS), Ok(None)));
    assert!(is_container(a.push(&c[1024..], MPS), &c));
}

#[test]
fn exact_multiple_needs_zlp() {
    assert!(needs_zlp(1024, 512));
    assert!(!needs_zlp(1023, 512));
    assert!(needs_zlp(0, 512));
    assert!(needs_zlp(128, 64));
    assert!(!needs_zlp(12, 64));
}

#[test]
fn zlp_after_exact_multiple_is_ignored() {
    let mut a = OutAssembler::new();
    let c = container(1024, 2);
    assert!(matches!(a.push(&c[..512], MPS), Ok(None)));
    assert!(is_container(a.push(&c[512..], MPS), &c));
    assert!(matches!(a.push(&[], MPS), Ok(None)));
    let cmd = container(12, 1);
    assert!(is_container(a.push(&cmd, MPS), &cmd));
}

#[test]
fn short_packet_before_length_is_error_then_recovers() {
    let mut a = OutAssembler::new();
    let c = container(1100, 2);
    assert!(matches!(a.push(&c[..512], MPS), Ok(None)));
    assert!(matches!(
        a.push(&c[512..612], MPS),
        Err(BulkError::ShortContainer)
    ));
    let cmd = container(12, 1);
    assert!(is_container(a.push(&cmd, MPS), &cmd));
}

#[test]
fn bad_length_rejected() {
    let mut a = OutAssembler::new();
    for declared in [0u32, 4, 11] {
        let mut p = container(12, 1);
        p[..4].copy_from_slice(&declared.to_le_bytes());
        assert!(matches!(a.push(&p, MPS), Err(BulkError::BadLength)));
    }
    // A packet that runs past its own declared length.
    let mut p = container(20, 1);
    p[..4].copy_from_slice(&16u32.to_le_bytes());
    assert!(matches!(a.push(&p, MPS), Err(BulkError::BadLength)));
    // Too short to carry a length at all.
    assert!(matches!(
        a.push(&[1, 2, 3], MPS),
        Err(BulkError::ShortContainer)
    ));
    let cmd = container(12, 1);
    assert!(is_container(a.push(&cmd, MPS), &cmd));
}

#[test]
fn oversized_data_container_is_discarded_then_next_command_parses() {
    let mut a = OutAssembler::new();
    let total: usize = 5 * 1024 * 1024;
    let mut head = vec![0u8; MPS];
    head[..4].copy_from_slice(&(total as u32).to_le_bytes());
    head[4..6].copy_from_slice(&2u16.to_le_bytes());
    let body = vec![0xA5u8; MPS];
    let mut sent = 0usize;
    let mut discarded = 0;
    while sent < total {
        let pkt: &[u8] = if sent == 0 { &head } else { &body };
        match a.push(pkt, MPS) {
            Ok(None) => {}
            Ok(Some(Out::Discarded)) => discarded += 1,
            other => panic!("unexpected {:?} at {sent}", other.map(|o| o.is_some())),
        }
        sent += MPS;
    }
    assert_eq!(discarded, 1, "exactly one Discarded at the declared end");
    // The host's ZLP after an exact multiple, then the next command.
    assert!(matches!(a.push(&[], MPS), Ok(None)));
    let cmd = container(12, 1);
    assert!(is_container(a.push(&cmd, MPS), &cmd));
}

#[test]
fn unknown_length_data_is_discarded_at_short_packet() {
    // MTP 1.1 §D.3: a > 4 GiB data phase carries 0xFFFFFFFF and ends at a
    // short packet.
    let mut a = OutAssembler::new();
    let mut head = vec![0u8; MPS];
    head[..4].copy_from_slice(&u32::MAX.to_le_bytes());
    head[4..6].copy_from_slice(&2u16.to_le_bytes());
    assert!(matches!(a.push(&head, MPS), Ok(None)));
    assert!(matches!(a.push(&[0u8; MPS], MPS), Ok(None)));
    assert!(matches!(a.push(&[0u8; 7], MPS), Ok(Some(Out::Discarded))));
    let cmd = container(12, 1);
    assert!(is_container(a.push(&cmd, MPS), &cmd));
}

#[test]
fn max_container_is_buffered() {
    let mut a = OutAssembler::new();
    let c = container(MAX_CONTAINER as u32, 2);
    let mut last = None;
    for p in c.chunks(MPS) {
        last = Some(a.push(p, MPS));
    }
    assert!(is_container(last.unwrap(), &c));
}

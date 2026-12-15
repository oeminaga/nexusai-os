//! Host tests for `kernel/group_store.rs` (redundancy group, 2026-12-09):
//! the persisted vote, the stored group log and member resolution.

extern crate alloc;

#[path = "../src/kernel/group_peer_hw.rs"]
#[allow(dead_code)]
mod group_peer_hw;
#[path = "../src/kernel/group_store.rs"]
mod group_store;

use group_store::*;
use nxgroup::decl::Decl;
use nxgroup::{Entry, EntryKind, MemberId, Persisted, ENTRY_MAX};

fn entry(term: u64, index: u64, len: usize) -> Entry {
    let mut body = [0u8; ENTRY_MAX];
    body[..len].fill(0xab);
    Entry {
        term,
        index,
        kind: EntryKind::Config,
        len: len as u8,
        body,
    }
}

#[test]
fn state_round_trips_and_refuses_damage() {
    let p = Persisted {
        term: 41,
        voted_for: Some(MemberId(3)),
    };
    let b = encode_state(p, 17);
    assert_eq!(decode_state(&b), Some((p, 17)));
    let none = Persisted {
        term: 2,
        voted_for: None,
    };
    assert_eq!(decode_state(&encode_state(none, 0)), Some((none, 0)));
    for i in 0..b.len() {
        let mut d = b;
        d[i] ^= 0x10;
        assert_eq!(decode_state(&d), None, "byte {i}");
    }
    assert_eq!(decode_state(&b[..b.len() - 1]), None);
    assert_eq!(decode_state(&[]), None);
}

#[test]
fn log_records_round_trip() {
    let want: Vec<Entry> = (1..=5u64)
        .map(|i| entry(i / 2 + 1, i, (i as usize * 19) % ENTRY_MAX))
        .collect();
    let file: Vec<u8> = want.iter().flat_map(|e| encode_entry(e)).collect();
    assert_eq!(file.len(), 5 * RECORD_LEN);
    let (got, damaged) = decode_log(&file);
    assert!(!damaged);
    assert_eq!(got, want);
}

#[test]
fn a_torn_or_damaged_tail_keeps_the_good_prefix() {
    let mut file = Vec::new();
    for i in 1..=4u64 {
        file.extend_from_slice(&encode_entry(&entry(1, i, 10)));
    }
    let torn = &file[..file.len() - 7];
    let (got, damaged) = decode_log(torn);
    assert!(damaged);
    assert_eq!(got.len(), 3);
    let mut bad = file.clone();
    bad[RECORD_LEN + 20] ^= 1;
    let (got, damaged) = decode_log(&bad);
    assert!(damaged);
    assert_eq!(got.len(), 1, "nothing after a damaged record is trusted");
    // Out of order is damage too.
    let mut swapped = Vec::new();
    swapped.extend_from_slice(&encode_entry(&entry(1, 2, 1)));
    swapped.extend_from_slice(&encode_entry(&entry(1, 1, 1)));
    assert_eq!(decode_log(&swapped).0.len(), 0);
}

#[test]
fn member_comes_from_the_device_address() {
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/nxgroup/ok_dual_arbiter.nxgr"
    ))
    .unwrap();
    let d = Decl::parse(&bytes).unwrap();
    assert_eq!(member_for_address(&d, [10, 0, 0, 12]), Some(MemberId(2)));
    assert_eq!(member_for_address(&d, [192, 168, 77, 1]), Some(MemberId(1)));
    assert_eq!(
        member_for_address(&d, [10, 0, 0, 10]),
        None,
        "the service address is no member"
    );
    assert_eq!(member_for_address(&d, [0, 0, 0, 0]), None);
}

#[test]
fn status_never_claims_fault_free() {
    for l in [
        status_role_word(nxgroup::Role::Leader, true),
        status_role_word(nxgroup::Role::Follower, false),
        status_role_word(nxgroup::Role::Alone, false),
        status_role_word(nxgroup::Role::Witness, false),
    ] {
        assert!(!l.contains("fault-free") && !l.contains("fail-safe"));
    }
    assert_eq!(
        status_role_word(nxgroup::Role::Leader, true),
        "leader (owns outputs)"
    );
    assert_eq!(
        status_role_word(nxgroup::Role::Leader, false),
        "leader (waiting to claim outputs)"
    );
    assert_eq!(status_role_word(nxgroup::Role::Follower, false), "standby");
}

#[test]
fn emulator_lines_parse_and_refuse_garbage() {
    use group_peer_hw::{parse_emu_line, EmuLine};
    assert_eq!(parse_emu_line("ARB 2"), Some(EmuLine::Arbiter(2)));
    assert_eq!(parse_emu_line("FENCED 1"), Some(EmuLine::Fenced(1)));
    assert_eq!(parse_emu_line("SELECT 1"), Some(EmuLine::Select(1)));
    assert_eq!(parse_emu_line("ALIVE 2 1"), Some(EmuLine::Alive(2, true)));
    assert_eq!(parse_emu_line("ALIVE 2 0"), Some(EmuLine::Alive(2, false)));
    assert_eq!(parse_emu_line("POWER 1"), Some(EmuLine::Power(true)));
    for bad in [
        "",
        "ARB",
        "ARB 0",
        "ARB x",
        "ARB 2 3",
        "ALIVE 2",
        "ALIVE 2 7",
        "POWER 2",
        "arb 2",
        "FENCE 1",
    ] {
        assert_eq!(parse_emu_line(bad), None, "{bad:?}");
    }
}

#[test]
fn no_peer_hw_never_confirms_a_fence() {
    use group_peer_hw::{NoPeerHw, PeerHw, PeerHwError};
    let mut hw = NoPeerHw;
    assert_eq!(hw.fence_peer(MemberId(2)), Err(PeerHwError::NoLine));
    assert_eq!(hw.peer_alive(MemberId(2)), None);
    assert_eq!(hw.claim_outputs(), Ok(()));
    assert_eq!(hw.arbiter(), None);
}

#[test]
fn release_drops_held_claim_and_sends_but_keeps_disk_outputs() {
    use nxgroup::{Msg, Output};
    let mut held = std::collections::VecDeque::new();
    held.push_back(Output::Persist(Persisted::default()));
    held.push_back(Output::Send {
        to: MemberId(2),
        msg: Msg::Heartbeat {
            term: 3,
            commit: 0,
            stamp: 9,
        },
    });
    held.push_back(Output::ClaimOutputs);
    held.push_back(Output::Committed(4));
    drop_stale_on_release(&mut held);
    assert!(
        !held.iter().any(|o| matches!(o, Output::ClaimOutputs)),
        "claim survived its release"
    );
    assert!(
        !held.iter().any(|o| matches!(o, Output::Send { .. })),
        "stale send survived"
    );
    assert_eq!(held.len(), 2);
}

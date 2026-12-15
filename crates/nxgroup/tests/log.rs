//! Group log: committed entries agree on every member.

mod common;
use common::*;
use nxgroup::*;

#[test]
fn committed_entries_agree() {
    let mut total = 0;
    for seed in 0..100u64 {
        let mut s = Sim::new(3, WitnessKind::None, false, seed);
        let mut r = Rng(seed * 2 + 1);
        let mut k = 0u32;
        while s.now < 40_000 {
            s.tick();
            if s.now % 200 == 0 {
                for l in s.leaders() {
                    k += 1;
                    let _ = s.propose(l, EntryKind::Config, &k.to_le_bytes());
                }
            }
            if s.now % 500 == 0 {
                let a = (r.next() % 3) as usize;
                let b = (r.next() % 3) as usize;
                match r.next() % 6 {
                    0 => s.crash(a),
                    1 | 2 => {
                        if !s.alive[a] {
                            s.restart(a)
                        }
                    }
                    3 => s.link[a][b] = false,
                    4 => s.cut(a, b),
                    _ => s.heal(),
                }
            }
        }
        s.heal();
        for i in 0..3 {
            if !s.alive[i] {
                s.restart(i);
            }
        }
        s.run(15_000);
        let c = s.groups[0].commit_index();
        assert!(c > 0, "nothing committed, seed {seed}");
        for i in 0..3 {
            assert_eq!(s.groups[i].commit_index(), c, "seed {seed}");
            assert_eq!(
                s.stored[i][..c as usize],
                s.stored[0][..c as usize],
                "seed {seed}"
            );
        }
        assert!(s.max_owners_seen <= 1);
        total += c;
    }
    assert!(
        total > 5000,
        "only {total} entries committed over all seeds"
    );
}

#[test]
fn minority_leader_cannot_commit() {
    let mut s = Sim::new(3, WitnessKind::None, false, 21);
    s.run(6000);
    let l = s.owners()[0];
    s.cut(l, (l + 1) % 3);
    s.cut(l, (l + 2) % 3);
    let idx = s.propose(l, EntryKind::Config, b"x").unwrap();
    s.run(900);
    assert!(s.groups[l].commit_index() < idx);
    s.run(2000);
    assert_eq!(
        s.propose(l, EntryKind::Config, b"y"),
        Err(ProposeError::NotLeader)
    );
    s.heal();
    s.run(10_000);
    let c = s.groups[l].commit_index();
    assert_eq!(
        s.stored[l][..c as usize],
        s.stored[(l + 1) % 3][..c as usize]
    );
}

#[test]
fn first_entry_of_every_term_is_a_role_change() {
    let mut s = Sim::new(3, WitnessKind::None, false, 22);
    for _ in 0..4 {
        s.run(8000);
        let l = s.owners()[0];
        s.propose(l, EntryKind::Config, b"c").unwrap();
        s.run(500);
        s.input(l, Input::StepDown);
    }
    s.run(8000);
    let log = &s.stored[0];
    assert!(log.len() >= 8);
    let mut term = 0;
    for e in log {
        if e.term != term {
            term = e.term;
            assert_eq!(e.kind, EntryKind::RoleChange);
        }
    }
}

#[test]
fn member_far_behind_catches_up() {
    let mut s = Sim::new(3, WitnessKind::None, false, 23);
    s.run(6000);
    let l = s.owners()[0];
    let f = (l + 1) % 3;
    s.crash(f);
    for k in 0..200u32 {
        s.propose(l, EntryKind::Config, &k.to_le_bytes()).unwrap();
        s.run(50);
    }
    assert!(s.groups[l].commit_index() >= 200);
    s.restart(f);
    s.run(10_000);
    assert_eq!(s.groups[f].commit_index(), s.groups[l].commit_index());
    assert_eq!(s.stored[f], s.stored[l]);
}

#[test]
fn propose_limits() {
    let mut s = Sim::new(3, WitnessKind::None, false, 24);
    s.run(6000);
    let l = s.owners()[0];
    assert_eq!(
        s.propose(l, EntryKind::Config, &[0; ENTRY_MAX + 1]),
        Err(ProposeError::TooLong)
    );
    assert_eq!(
        s.propose((l + 1) % 3, EntryKind::Config, b"x"),
        Err(ProposeError::NotLeader)
    );
    s.cut(l, (l + 1) % 3);
    s.cut(l, (l + 2) % 3);
    let mut full = false;
    for _ in 0..LOG_CAP + 1 {
        full |= s.propose(l, EntryKind::Config, b"x") == Err(ProposeError::Full);
    }
    assert!(full, "uncommitted entries must stay within the ring");
}

/// Security review 2026-12-09: a leader whose ring was full of waiting
/// entries could not write its own RoleChange, and without an entry of the
/// current term nothing is ever committed again.
#[test]
fn a_new_leader_can_always_write_its_role_change() {
    let mut s = Sim::new(2, WitnessKind::None, false, 25);
    s.run(6000);
    let l = s.owners()[0];
    s.crash(1 - l);
    while s.propose(l, EntryKind::Config, b"x") != Err(ProposeError::Full) {}
    for _ in 0..5 {
        s.input(l, Input::StepDown);
        s.run(1500);
        let before = s.stored[l].len();
        s.input(l, Input::ManualTakeover);
        assert_eq!(s.owners(), vec![l]);
        let e = *s.stored[l].last().unwrap();
        assert_eq!(s.stored[l].len(), before + 1);
        assert_eq!(
            (e.kind, e.term),
            (EntryKind::RoleChange, s.groups[l].term())
        );
    }
    assert_eq!(s.events(Event::LogStalled), 0);
    s.restart(1 - l);
    s.run(5000);
    assert_eq!(s.groups[l].commit_index(), s.groups[l].last_index());
    assert_eq!(s.stored[0], s.stored[1]);
}

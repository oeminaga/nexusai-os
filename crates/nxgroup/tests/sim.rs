//! Election and lease behaviour, checked in the simulator.

mod common;
use common::*;
use nxgroup::*;

#[test]
fn three_members_elect_one_leader() {
    let mut s = Sim::new(3, WitnessKind::None, false, 1);
    s.run(5000);
    let l = s.leaders();
    assert_eq!(l.len(), 1);
    let id = s.cfgs[l[0]].me;
    for g in &s.groups {
        assert_eq!(g.leader(), Some(id));
    }
    assert_eq!(s.owners(), l);
}

#[test]
fn never_two_owners() {
    let mut elections = 0;
    for seed in 0..200u64 {
        let mut s = Sim::new(3, WitnessKind::None, false, seed);
        let mut r = Rng(seed * 2 + 1);
        while s.now < 60_000 {
            s.tick();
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
        assert!(s.max_owners_seen <= 1, "two owners, seed {seed}");
        elections += s.events(Event::BecameLeader);
    }
    // The property is empty unless leadership really moved around.
    assert!(elections > 1000, "only {elections} elections");
}

#[test]
fn leader_crash_takeover_under_5s() {
    let mut s = Sim::new(3, WitnessKind::None, false, 3);
    s.run(6000);
    let old = s.owners()[0];
    s.crash(old);
    let t0 = s.now;
    while s.owners().is_empty() {
        s.tick();
        assert!(s.now - t0 <= 5000, "no takeover within 5 s");
    }
    assert_ne!(s.owners()[0], old);
}

#[test]
fn stalled_leader_releases_first() {
    let mut s = Sim::new(3, WitnessKind::None, false, 4);
    s.run(6000);
    let l = s.owners()[0];
    s.stall(l, 3000);
    s.run(2990);
    assert!(
        s.groups[l].owns_outputs(),
        "a stalled member cannot have let go yet"
    );
    let mark = s.trace.len();
    s.tick();
    let first = s.trace[mark..].iter().find(|(_, m, _)| *m == l).unwrap();
    assert_eq!(first.2, Output::ReleaseOutputs);
    assert!(!s.groups[l].owns_outputs());
}

#[test]
fn stalled_leader_is_fenced_before_the_claim() {
    let mut s = Sim::new(2, WitnessKind::VendorArbiter, true, 5);
    s.run(6000);
    let l = s.owners()[0];
    let other = 1 - l;
    s.stall(l, 60_000);
    let mark = s.trace.len();
    for _ in 0..600 {
        s.tick();
        let me = s.cfgs[other].me;
        s.input(other, Input::ArbiterSays { leader: me });
    }
    let mine: Vec<Output> = s.trace[mark..]
        .iter()
        .filter(|(_, m, _)| *m == other)
        .map(|t| t.2)
        .collect();
    let fence = mine.iter().position(|o| matches!(o, Output::Fence { .. }));
    let claim = mine.iter().position(|o| *o == Output::ClaimOutputs);
    assert!(fence.is_some() && claim.is_some());
    assert!(fence < claim);
    assert!(s.max_owners_seen <= 1);
}

#[test]
fn one_way_link_single_owner() {
    for (a, b) in [(0, 1), (1, 0), (0, 2), (2, 1)] {
        let mut s = Sim::new(3, WitnessKind::None, false, 6);
        s.run(6000);
        s.link[a][b] = false;
        s.run(30_000);
        assert!(s.max_owners_seen <= 1);
        assert_eq!(
            s.owners().len(),
            1,
            "group lost its leader on a one-way link"
        );
    }
}

#[test]
fn duplicate_id_goes_alone() {
    let mut s = Sim::new(3, WitnessKind::None, false, 7);
    s.run(6000);
    let l = s.owners()[0];
    let me = s.cfgs[l].me;
    s.input(
        l,
        Input::Recv {
            from: me,
            msg: Msg::Heartbeat {
                term: 1,
                commit: 0,
                stamp: 0,
            },
        },
    );
    assert_eq!(s.groups[l].role(), Role::Alone);
    assert!(!s.groups[l].owns_outputs());
    assert_eq!(s.events(Event::DuplicateId), 1);
}

#[test]
fn flapping_link_bounded_changes() {
    let mut s = Sim::new(3, WitnessKind::None, false, 8);
    s.run(6000);
    let l = s.owners()[0];
    let f = (l + 1) % 3;
    let before = s.events(Event::BecameLeader);
    let mut cut = false;
    while s.now < 66_000 {
        s.tick();
        if s.now % 300 == 0 {
            cut = !cut;
            s.link[l][f] = !cut;
            s.link[f][l] = !cut;
        }
    }
    assert!(s.events(Event::BecameLeader) - before <= 40);
    assert!(s.max_owners_seen <= 1);
}

#[test]
fn two_members_no_witness_no_auto() {
    let mut s = Sim::new(2, WitnessKind::None, false, 9);
    assert!(!s.groups[0].auto_takeover());
    s.run(6000);
    assert_eq!(s.owners().len(), 1, "both alive: they agree on a leader");
    let l = s.owners()[0];
    let other = 1 - l;

    // Standby lost: the leader continues.
    s.crash(other);
    s.run(10_000);
    assert_eq!(s.owners(), vec![l]);
    s.restart(other);
    s.run(5000);
    assert_eq!(s.owners(), vec![l]);

    // Leader lost: the standby never takes over by itself.
    s.crash(l);
    s.run(30_000);
    assert!(s.owners().is_empty());
    s.input(other, Input::ManualTakeover);
    assert_eq!(s.owners(), vec![other]);
}

#[test]
fn manual_takeover_refused_while_the_leader_is_heard() {
    let mut s = Sim::new(2, WitnessKind::None, false, 10);
    s.run(6000);
    let l = s.owners()[0];
    s.input(1 - l, Input::ManualTakeover);
    assert_eq!(s.owners(), vec![l]);
}

#[test]
fn two_members_arbiter_decides() {
    let mut s = Sim::new(2, WitnessKind::VendorArbiter, false, 11);
    s.run(6000);
    let l = s.owners()[0];
    let other = 1 - l;
    s.cut(0, 1);
    let chosen = s.cfgs[other].me;
    for _ in 0..800 {
        s.tick();
        s.input(0, Input::ArbiterSays { leader: chosen });
        s.input(1, Input::ArbiterSays { leader: chosen });
    }
    assert_eq!(s.owners(), vec![other]);
    assert!(s.max_owners_seen <= 1);
}

#[test]
fn step_down_hands_over() {
    let mut s = Sim::new(3, WitnessKind::None, false, 12);
    s.run(6000);
    let l = s.owners()[0];
    s.input(l, Input::StepDown);
    assert!(s.owners().is_empty());
    s.run(8000);
    assert_eq!(s.owners().len(), 1);
    assert_ne!(s.owners()[0], l);
}

#[test]
fn witness_member_votes_but_never_leads() {
    let mut s = Sim::new(3, WitnessKind::Member(MemberId(3)), false, 13);
    assert_eq!(s.groups[2].role(), Role::Witness);
    s.run(6000);
    let l = s.owners()[0];
    assert_ne!(l, 2);
    s.crash(l);
    s.run(8000);
    assert_eq!(s.owners(), vec![1 - l]);
    assert_eq!(s.groups[2].role(), Role::Witness);
}

#[test]
fn persist_comes_before_a_granted_vote() {
    let mut s = Sim::new(3, WitnessKind::None, false, 14);
    s.run(6000);
    for m in 0..3 {
        let outs: Vec<Output> = s.trace.iter().filter(|t| t.1 == m).map(|t| t.2).collect();
        for (i, o) in outs.iter().enumerate() {
            if let Output::Send {
                msg:
                    Msg::VoteAck {
                        granted: true,
                        pre: false,
                        term,
                    },
                ..
            } = o
            {
                let ok = outs[..i]
                    .iter()
                    .rev()
                    .any(|p| matches!(p, Output::Persist(p) if p.term == *term));
                assert!(ok, "vote left before the term was persisted");
            }
        }
    }
}

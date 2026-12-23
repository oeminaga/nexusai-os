//! Numbers no correct member can send (fuzz-nightly 2026-12-23): a term or
//! an index at the top of `u64` must not overflow, wrap or be stored.

use nxgroup::*;

const ME: MemberId = MemberId(1);
const PEER: MemberId = MemberId(2);

fn group(term: u64) -> Group {
    member(ME, 3, term)
}

fn member(me: MemberId, n: usize, term: u64) -> Group {
    let mut members = [None; MAX_MEMBERS];
    for (i, m) in members.iter_mut().enumerate().take(n) {
        *m = Some(MemberId(i as u8 + 1));
    }
    let cfg = Config {
        me,
        members,
        witness: WitnessKind::None,
        has_fence: false,
        timing: Timing {
            heartbeat_ms: 100,
            lease_ms: 1000,
            elect_min_ms: 1500,
            elect_max_ms: 3000,
        },
        decl_hash: [0; 32],
    };
    let state = Persisted {
        term,
        voted_for: None,
    };
    Group::new(cfg, state, 1, 0)
}

fn step(g: &mut Group, now: u64, input: Input) -> Vec<Output> {
    let mut out = OutBuf::new();
    g.step(now, input, &mut out);
    assert_eq!(out.dropped(), 0);
    out.iter().collect()
}

fn recv(g: &mut Group, now: u64, msg: Msg) -> Vec<Output> {
    step(g, now, Input::Recv { from: PEER, msg })
}

fn leader() -> (Group, u64) {
    let mut g = group(0);
    let now = 4000;
    step(&mut g, now, Input::Tick);
    for pre in [true, false] {
        let msg = Msg::VoteAck {
            term: 1,
            granted: true,
            pre,
        };
        recv(&mut g, now, msg);
    }
    assert_eq!(g.role(), Role::Leader);
    (g, now)
}

fn entry(term: u64) -> Entry {
    Entry {
        term,
        index: 1,
        kind: EntryKind::Config,
        len: 0,
        body: [0; ENTRY_MAX],
    }
}

fn append(term: u64, entry: Entry) -> Msg {
    Msg::Append {
        term,
        prev_index: 0,
        prev_term: 0,
        commit: 0,
        entry: Some(entry),
    }
}

fn every_message(term: u64) -> [Msg; 6] {
    [
        Msg::Heartbeat {
            term,
            commit: 0,
            stamp: 0,
        },
        Msg::HeartbeatAck { term, stamp: 0 },
        Msg::VoteReq {
            term,
            last_index: 0,
            last_term: 0,
            pre: false,
        },
        Msg::VoteAck {
            term,
            granted: false,
            pre: false,
        },
        append(term, entry(0)),
        Msg::AppendAck {
            term,
            index: 0,
            ok: false,
        },
    ]
}

/// `term` changes nothing in a member at `own`, which still elects after it.
fn ignored(own: u64, term: u64) {
    for msg in every_message(term) {
        let mut g = group(own);
        assert!(recv(&mut g, 10, msg).is_empty(), "{own} {msg:?}");
        assert_eq!(g.term(), own, "{msg:?}");
        step(&mut g, 4000, Input::Tick);
        assert_eq!(g.role(), Role::Candidate);
    }
}

#[test]
fn a_term_above_the_limit_is_ignored_in_every_message() {
    for own in [5, TERM_MAX - 1] {
        ignored(own, TERM_MAX + 1);
        ignored(own, u64::MAX);
    }
}

/// One message raises the term by the jump limit at most, and nothing else
/// in it is used.
#[test]
fn a_term_far_ahead_is_followed_in_steps() {
    for term in [5 + TERM_JUMP_MAX + 1, TERM_MAX - 1, TERM_MAX] {
        for msg in every_message(term) {
            let mut g = group(5);
            let out = recv(&mut g, 10, msg);
            let near = Persisted {
                term: 5 + TERM_JUMP_MAX,
                voted_for: None,
            };
            assert_eq!(out, [Output::Persist(near)], "{msg:?}");
            assert_eq!((g.last_index(), g.leader()), (0, None));
            step(&mut g, 4000, Input::Tick);
            assert_eq!(g.role(), Role::Candidate);
        }
    }
}

#[test]
fn a_member_that_was_away_follows_up_to_the_jump_limit() {
    for term in [6, 5 + TERM_JUMP_MAX] {
        for msg in every_message(term) {
            let mut g = group(5);
            recv(&mut g, 10, msg);
            assert_eq!(g.term(), term, "{msg:?}");
        }
    }
}

#[test]
fn at_the_last_term_there_is_no_election_and_no_wrap() {
    for term in [TERM_MAX, u64::MAX] {
        let mut g = group(term);
        for now in (0..20_000).step_by(100) {
            assert!(step(&mut g, now, Input::Tick).is_empty());
        }
        let out = step(&mut g, 20_000, Input::ManualTakeover);
        assert_eq!(out, [Output::Event(Event::TakeoverRefused)]);
        assert_eq!((g.term(), g.role()), (term, Role::Follower));
        assert!(!g.owns_outputs());
    }
}

#[test]
fn an_ack_beyond_the_log_neither_wraps_nor_skips_entries() {
    for ok in [true, false] {
        for index in [2, u64::MAX - 1, u64::MAX] {
            let (mut g, now) = leader();
            let ack = Msg::AppendAck { term: 1, index, ok };
            recv(&mut g, now, ack);
            let mut out = OutBuf::new();
            let new = g.propose(now, EntryKind::Config, b"x", &mut out).unwrap();
            recv(&mut g, now, ack);
            let sent = step(&mut g, now + 100, Input::Tick);
            let positions: Vec<u64> = out
                .iter()
                .chain(sent)
                .filter_map(|o| match o {
                    Output::Send {
                        to: PEER,
                        msg: Msg::Append { prev_index, .. },
                    } => Some(prev_index),
                    _ => None,
                })
                .collect();
            assert!(!positions.is_empty());
            assert!(positions.iter().all(|p| *p <= new), "{positions:?}");
        }
    }
}

#[test]
fn an_entry_newer_than_its_leader_is_not_stored() {
    let mut g = group(0);
    assert!(recv(&mut g, 10, append(3, entry(4))).is_empty());
    assert_eq!((g.last_index(), g.term()), (0, 0));
    recv(&mut g, 20, append(3, entry(3)));
    assert_eq!((g.last_index(), g.term()), (1, 3));
}

/// Terms further apart than the jump limit, e.g. a member with a blank
/// store: the group converges and elects, and at no point do two members
/// own the outputs, also when an operator takes over on both.
#[test]
fn members_far_apart_converge_with_one_owner() {
    const FAR: u64 = 3 * TERM_JUMP_MAX + 7;
    for (n, terms) in [
        (2, [0, FAR, 0]),
        (3, [0, FAR, FAR]),
        (3, [0, FAR, 0]),
        (3, [0, 0, FAR]),
    ] {
        for first in 0..n {
            let mut g: Vec<Group> = (0..n)
                .map(|i| member(MemberId(i as u8 + 1), n, terms[i]))
                .collect();
            for now in (100..30_000).step_by(100) {
                let mut inputs = vec![vec![Input::Tick]; n];
                // The first one as early as it can be: no message yet.
                if now == 100 {
                    inputs[first].push(Input::ManualTakeover);
                }
                if now == 200 {
                    inputs[(first + 1) % n].push(Input::ManualTakeover);
                }
                // Deliver until nobody answers any more.
                while inputs.iter().any(|q| !q.is_empty()) {
                    let mut next = vec![vec![]; n];
                    for i in 0..n {
                        for input in std::mem::take(&mut inputs[i]) {
                            for o in step(&mut g[i], now, input) {
                                if let Output::Send { to, msg } = o {
                                    let from = MemberId(i as u8 + 1);
                                    next[to.0 as usize - 1].push(Input::Recv { from, msg });
                                }
                            }
                        }
                    }
                    inputs = next;
                }
                let owners = g.iter().filter(|g| g.owns_outputs()).count();
                assert!(owners <= 1, "{owners} owners at {now}, {terms:?} {first}");
            }
            assert!(g.iter().all(|m| m.term() == g[0].term() && m.term() >= FAR));
            assert_eq!(g.iter().filter(|m| m.role() == Role::Leader).count(), 1);
        }
    }
}

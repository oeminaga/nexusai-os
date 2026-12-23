//! Numbers no correct member can send (fuzz-nightly 2026-12-23): a term or
//! an index at the top of `u64` must not overflow, wrap or be stored.

use nxgroup::*;

const ME: MemberId = MemberId(1);
const PEER: MemberId = MemberId(2);

fn group(term: u64) -> Group {
    let mut members = [None; MAX_MEMBERS];
    for (i, m) in members.iter_mut().enumerate().take(3) {
        *m = Some(MemberId(i as u8 + 1));
    }
    let cfg = Config {
        me: ME,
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

#[test]
fn a_term_far_above_the_own_one_is_ignored_in_every_message() {
    for term in [5 + TERM_JUMP_MAX + 1, TERM_MAX - 1, TERM_MAX] {
        ignored(5, term);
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

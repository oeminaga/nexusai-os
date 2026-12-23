//! Election and lease state machine.
//!
//! The one rule everything else serves: two members never own the outputs
//! at the same time.  Three mechanisms give it, and each is needed:
//!
//! 1. A leader counts its lease from the SEND time of a heartbeat that a
//!    majority answered, and releases the outputs when that is older than
//!    `lease_ms`.  (Counting from the arrival of the answer would let a
//!    slow network stretch the lease.)
//! 2. A member that heard a leader refuses every vote for `elect_min_ms`,
//!    which is longer than the lease.  So by the time a majority can elect
//!    someone else, the old leader's lease has run out.
//! 3. A new leader still waits `lease_ms` + 25 % before it claims.  This
//!    covers a voter that restarted and forgot it had just heard the old
//!    leader, and clocks that do not run at quite the same rate.
//!
//! Terms and votes follow Raft; a pre-vote round keeps a cut-off member
//! from raising the term of a working group.

use crate::log::Log;
use crate::{
    Config, Entry, EntryKind, Event, Input, MemberId, Msg, OutBuf, Output, Persisted, ProposeError,
    Role, WitnessKind, MAX_MEMBERS,
};

pub struct Group {
    cfg: Config,
    n: usize,
    me_idx: usize,
    role: Role,
    term: u64,
    voted_for: Option<MemberId>,
    leader: Option<MemberId>,
    owns: bool,
    /// Leadership taken by operator command: kept without a majority.
    forced: bool,
    last_step: u64,
    heard_at: [Option<u64>; MAX_MEMBERS],
    lost: [bool; MAX_MEMBERS],
    /// Newest heartbeat send time each member answered, this term.
    ack_stamp: [Option<u64>; MAX_MEMBERS],
    leader_heard_at: Option<u64>,
    elect_deadline: u64,
    next_heartbeat: u64,
    pre_phase: bool,
    votes: u8,
    claim_at: Option<u64>,
    fence_pending: Option<MemberId>,
    arbiter: Option<(MemberId, u64)>,
    witness_lost: bool,
    rng: u64,
    log: Log,
    /// Leader only: next entry to send to each member, and how far each
    /// member's log is known to match.
    next_index: [u64; MAX_MEMBERS],
    match_index: [u64; MAX_MEMBERS],
    need_pending: [bool; MAX_MEMBERS],
}

impl Group {
    pub fn new(cfg: Config, persisted: Persisted, seed: u64, now_ms: u64) -> Self {
        let n = cfg.members.iter().flatten().count();
        let me_idx = cfg
            .members
            .iter()
            .position(|m| *m == Some(cfg.me))
            .unwrap_or(MAX_MEMBERS);
        let role = if me_idx == MAX_MEMBERS {
            Role::Alone
        } else if cfg.witness == WitnessKind::Member(cfg.me) {
            Role::Witness
        } else {
            Role::Follower
        };
        let mut g = Self {
            cfg,
            n,
            me_idx: me_idx.min(MAX_MEMBERS - 1),
            role,
            term: persisted.term,
            voted_for: persisted.voted_for,
            leader: None,
            owns: false,
            forced: false,
            last_step: now_ms,
            heard_at: [None; MAX_MEMBERS],
            lost: [false; MAX_MEMBERS],
            ack_stamp: [None; MAX_MEMBERS],
            leader_heard_at: None,
            elect_deadline: 0,
            next_heartbeat: 0,
            pre_phase: false,
            votes: 0,
            claim_at: None,
            fence_pending: None,
            arbiter: None,
            witness_lost: false,
            rng: seed | 1,
            log: Log::new(),
            next_index: [1; MAX_MEMBERS],
            match_index: [0; MAX_MEMBERS],
            need_pending: [false; MAX_MEMBERS],
        };
        g.reset_election(now_ms);
        g
    }

    pub fn role(&self) -> Role {
        self.role
    }
    pub fn term(&self) -> u64 {
        self.term
    }
    pub fn voted_for(&self) -> Option<MemberId> {
        self.voted_for
    }
    pub fn leader(&self) -> Option<MemberId> {
        self.leader
    }
    pub fn owns_outputs(&self) -> bool {
        self.owns
    }
    /// False for two members with no witness: neither can tell a dead peer
    /// from a cut cable, so only an operator may move the outputs.
    pub fn auto_takeover(&self) -> bool {
        !(self.cfg.witness == WitnessKind::None && self.n == 2)
    }
    pub fn commit_index(&self) -> u64 {
        self.log.commit
    }
    pub fn last_index(&self) -> u64 {
        self.log.last_index
    }
    /// An entry still in the ring (the newest `LOG_CAP`).
    pub fn entry(&self, index: u64) -> Option<&Entry> {
        self.log.get(index)
    }

    /// Replay the stored log after a restart, oldest first, before the
    /// first `step`.  False = not the next index (the store is damaged).
    pub fn load_entry(&mut self, e: Entry) -> bool {
        if e.index != self.log.last_index + 1 || e.term < self.log.last_term {
            return false;
        }
        self.log.push(e);
        true
    }

    /// After `load_entry`: the commit index the store recorded.  Without it
    /// a restarted member would count its whole log as waiting for a
    /// majority and refuse new entries.  Safe because a commit is never
    /// undone and `StoreEntry` always precedes the `Committed` that covers
    /// it.
    pub fn restore_commit(&mut self, index: u64) {
        self.log.commit = index.min(self.log.last_index);
    }

    /// Leader only.  The entry is stored at once and committed when a
    /// majority of MEMBERS holds it; the vendor arbiter holds no log and
    /// does not count here.
    pub fn propose(
        &mut self,
        _now_ms: u64,
        kind: EntryKind,
        body: &[u8],
        out: &mut OutBuf,
    ) -> Result<u64, ProposeError> {
        if self.role != Role::Leader {
            return Err(ProposeError::NotLeader);
        }
        if body.len() > crate::ENTRY_MAX {
            return Err(ProposeError::TooLong);
        }
        // Callers may fill half the ring with waiting entries.  The other
        // half is kept for the RoleChange each new leader must write: with
        // no entry of the current term nothing is ever committed again
        // (security review 2026-12-09).
        if self.log.last_index - self.log.commit >= crate::LOG_CAP as u64 / 2 {
            return Err(ProposeError::Full);
        }
        Ok(self.append_own(kind, body, out))
    }

    /// Store and send an entry of this leader's term.  The caller checked
    /// the length and that the ring has room.
    fn append_own(&mut self, kind: EntryKind, body: &[u8], out: &mut OutBuf) -> u64 {
        let mut e = Entry {
            term: self.term,
            index: self.log.last_index + 1,
            kind,
            len: body.len() as u8,
            body: [0; crate::ENTRY_MAX],
        };
        e.body[..body.len()].copy_from_slice(body);
        self.log.push(e);
        out.push(Output::StoreEntry(e));
        for (i, _) in self.others().collect::<Others>().iter() {
            if self.next_index[i] == e.index {
                self.send_append(i, out);
            }
        }
        self.advance_commit(out);
        e.index
    }

    fn send_append(&mut self, i: usize, out: &mut OutBuf) {
        let Some(to) = self.cfg.members[i] else {
            return;
        };
        let next = self.next_index[i];
        if next > self.log.last_index {
            let msg = Msg::Append {
                term: self.term,
                prev_index: self.log.last_index,
                prev_term: self.log.last_term,
                commit: self.log.commit,
                entry: None,
            };
            out.push(Output::Send { to, msg });
            return;
        }
        match (self.log.get(next).copied(), self.log.term_at(next - 1)) {
            (Some(entry), Some(prev_term)) => {
                let msg = Msg::Append {
                    term: self.term,
                    prev_index: next - 1,
                    prev_term,
                    commit: self.log.commit,
                    entry: Some(entry),
                };
                out.push(Output::Send { to, msg });
            }
            _ => {
                if !self.need_pending[i] {
                    self.need_pending[i] = true;
                    out.push(Output::NeedEntry { to, index: next });
                }
            }
        }
    }

    fn advance_commit(&mut self, out: &mut OutBuf) {
        let need = self.n / 2 + 1;
        let mut n = self.log.last_index;
        while n > self.log.commit {
            let mut count = 1;
            for (i, _) in self.others() {
                if self.match_index[i] >= n {
                    count += 1;
                }
            }
            // Only an entry of this leader's own term is committed by
            // counting; older ones follow with it.
            if count >= need && self.log.term_at(n) == Some(self.term) {
                self.log.commit = n;
                out.push(Output::Committed(n));
                return;
            }
            n -= 1;
        }
    }

    fn up_to_date(&self, last_index: u64, last_term: u64) -> bool {
        (last_term, last_index) >= (self.log.last_term, self.log.last_index)
    }

    fn on_append(
        &mut self,
        from: MemberId,
        prev_index: u64,
        prev_term: u64,
        commit: u64,
        entry: Option<Entry>,
        out: &mut OutBuf,
    ) {
        let nack = |index: u64, term: u64| Output::Send {
            to: from,
            msg: Msg::AppendAck {
                term,
                index,
                ok: false,
            },
        };
        if prev_index > self.log.last_index {
            out.push(nack(self.log.last_index, self.term));
            return;
        }
        // `None` = older than the ring = committed = the same everywhere.
        if let Some(t) = self.log.term_at(prev_index) {
            if t != prev_term {
                if prev_index <= self.log.commit {
                    return; // a committed entry cannot differ: stale or bad message
                }
                out.push(nack(prev_index - 1, self.term));
                return;
            }
        }
        let mut matched = prev_index;
        if let Some(e) = entry {
            if e.index != prev_index + 1 {
                return;
            }
            let have = if e.index > self.log.last_index {
                false
            } else {
                // Older than the ring counts as "have it".
                self.log.term_at(e.index).is_none_or(|t| t == e.term)
            };
            if !have {
                if e.index <= self.log.last_index {
                    if prev_index < self.log.commit {
                        return;
                    }
                    self.log.truncate(prev_index, prev_term);
                    out.push(Output::TruncateTo(prev_index));
                }
                self.log.push(e);
                out.push(Output::StoreEntry(e));
            }
            matched = e.index;
        }
        let new_commit = commit.min(matched);
        if new_commit > self.log.commit {
            self.log.commit = new_commit;
            out.push(Output::Committed(new_commit));
        }
        let msg = Msg::AppendAck {
            term: self.term,
            index: matched,
            ok: true,
        };
        out.push(Output::Send { to: from, msg });
    }

    fn on_append_ack(&mut self, i: usize, index: u64, ok: bool, out: &mut OutBuf) {
        self.need_pending[i] = false;
        // A peer cannot hold more of this leader's log than there is; an
        // index beyond it would move `next_index` past the end or overflow.
        let index = index.min(self.log.last_index);
        if ok {
            if index > self.match_index[i] {
                self.match_index[i] = index;
            }
            if index + 1 > self.next_index[i] {
                self.next_index[i] = index + 1;
            }
            self.advance_commit(out);
            if self.next_index[i] <= self.log.last_index {
                self.send_append(i, out);
            }
        } else {
            let down = self.next_index[i].saturating_sub(1).min(index + 1).max(1);
            if down != self.next_index[i] {
                self.next_index[i] = down;
                self.send_append(i, out);
            }
        }
    }

    pub fn member_lost(&self, id: MemberId) -> bool {
        self.idx(id).is_some_and(|i| self.lost[i])
    }

    fn lease(&self) -> u64 {
        u64::from(self.cfg.timing.lease_ms)
    }
    fn idx(&self, id: MemberId) -> Option<usize> {
        self.cfg.members.iter().position(|m| *m == Some(id))
    }
    fn voters(&self) -> usize {
        self.n + usize::from(self.cfg.witness == WitnessKind::VendorArbiter)
    }
    fn majority(&self) -> usize {
        self.voters() / 2 + 1
    }
    fn arbiter_for_me(&self, now: u64) -> bool {
        matches!(self.arbiter, Some((m, at)) if m == self.cfg.me && now.saturating_sub(at) <= self.lease())
    }
    fn others(&self) -> impl Iterator<Item = (usize, MemberId)> + '_ {
        let me = self.cfg.me;
        self.cfg
            .members
            .iter()
            .enumerate()
            .filter_map(move |(i, m)| m.filter(|m| *m != me).map(|m| (i, m)))
    }

    fn rand(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }
    fn reset_election(&mut self, now: u64) {
        let t = self.cfg.timing;
        let span = u64::from(t.elect_max_ms.saturating_sub(t.elect_min_ms)) + 1;
        self.elect_deadline = now + u64::from(t.elect_min_ms) + self.rand() % span;
    }

    fn lease_ok(&self, now: u64) -> bool {
        let lease = self.lease();
        let mut count = 1 + usize::from(self.arbiter_for_me(now));
        for (i, _) in self.others() {
            if matches!(self.ack_stamp[i], Some(s) if now < s + lease) {
                count += 1;
            }
        }
        count >= self.majority()
    }

    /// A leader is sticky to itself; anyone else is sticky to a leader it
    /// heard within the shortest election timeout.
    fn sticky(&self, now: u64) -> bool {
        self.role == Role::Leader
            || matches!(self.leader_heard_at,
                Some(t) if now.saturating_sub(t) < u64::from(self.cfg.timing.elect_min_ms))
    }

    fn persist(&self, out: &mut OutBuf) {
        out.push(Output::Persist(Persisted {
            term: self.term,
            voted_for: self.voted_for,
        }));
    }

    fn lose_leadership(&mut self, now: u64, out: &mut OutBuf) {
        if self.owns {
            self.owns = false;
            out.push(Output::ReleaseOutputs);
        }
        if self.role == Role::Leader {
            self.role = Role::Follower;
            self.leader = None;
            out.push(Output::Event(Event::LostLeadership));
        }
        self.claim_at = None;
        self.fence_pending = None;
        self.forced = false;
        self.reset_election(now);
    }

    fn adopt_term(&mut self, term: u64, now: u64, out: &mut OutBuf) {
        // Release first: nothing may be sent in the new term while this
        // member still drives the outputs of the old one.
        self.lose_leadership(now, out);
        self.term = term;
        self.voted_for = None;
        self.pre_phase = false;
        if self.role == Role::Candidate {
            self.role = Role::Follower;
        }
        self.persist(out);
    }

    fn send_all(&self, msg: Msg, out: &mut OutBuf) {
        for (_, to) in self.others() {
            out.push(Output::Send { to, msg });
        }
    }

    fn start_prevote(&mut self, now: u64, out: &mut OutBuf) {
        if self.term >= crate::TERM_MAX {
            // No term is left to vote in: no leader rather than two.
            self.reset_election(now);
            return;
        }
        self.role = Role::Candidate;
        self.pre_phase = true;
        self.leader = None;
        self.votes = 1 << self.me_idx;
        self.reset_election(now);
        self.send_all(
            Msg::VoteReq {
                term: self.term + 1,
                last_index: self.log.last_index,
                last_term: self.log.last_term,
                pre: true,
            },
            out,
        );
        self.tally(now, out);
    }

    fn start_vote(&mut self, now: u64, out: &mut OutBuf) {
        self.term += 1;
        self.voted_for = Some(self.cfg.me);
        self.persist(out);
        self.pre_phase = false;
        self.votes = 1 << self.me_idx;
        self.send_all(
            Msg::VoteReq {
                term: self.term,
                last_index: self.log.last_index,
                last_term: self.log.last_term,
                pre: false,
            },
            out,
        );
        self.tally(now, out);
    }

    fn tally(&mut self, now: u64, out: &mut OutBuf) {
        if self.role != Role::Candidate {
            return;
        }
        let count = self.votes.count_ones() as usize + usize::from(self.arbiter_for_me(now));
        if count < self.majority() {
            return;
        }
        if self.pre_phase {
            self.start_vote(now, out);
        } else {
            self.become_leader(now, out);
        }
    }

    fn become_leader(&mut self, now: u64, out: &mut OutBuf) {
        let previous = self.leader.filter(|l| *l != self.cfg.me);
        self.role = Role::Leader;
        self.leader = Some(self.cfg.me);
        self.leader_heard_at = None;
        out.push(Output::Event(Event::BecameLeader));
        let votes = self.votes;
        for (i, _) in self.others().collect::<Others>().iter() {
            self.ack_stamp[i] = if votes & (1 << i) != 0 {
                Some(now)
            } else {
                None
            };
        }
        self.claim_at = Some(now + self.lease() * 5 / 4);
        // With two members the peer is the only possible other owner.
        let target = previous.or_else(|| {
            if self.n == 2 {
                self.others().next().map(|(_, m)| m)
            } else {
                None
            }
        });
        if let (true, Some(member)) = (self.cfg.has_fence, target) {
            if self.member_silent(member, now) {
                self.fence_pending = Some(member);
                out.push(Output::Fence { member });
            }
        }
        self.heartbeat(now, out);
        self.next_index = [self.log.last_index + 1; MAX_MEMBERS];
        self.match_index = [0; MAX_MEMBERS];
        self.need_pending = [false; MAX_MEMBERS];
        // The first entry of the term.  Committing it also commits what
        // earlier leaders left behind.
        if self.log.last_index - self.log.commit < crate::LOG_CAP as u64 - 1 {
            self.append_own(EntryKind::RoleChange, &[self.cfg.me.0], out);
        } else {
            // Dozens of leadership changes with no commit in between.
            out.push(Output::Event(Event::LogStalled));
        }
    }

    fn member_silent(&self, id: MemberId, now: u64) -> bool {
        match self.idx(id).and_then(|i| self.heard_at[i]) {
            Some(t) => now.saturating_sub(t) >= self.lease(),
            None => true,
        }
    }

    fn heartbeat(&mut self, now: u64, out: &mut OutBuf) {
        self.next_heartbeat = now + u64::from(self.cfg.timing.heartbeat_ms);
        self.send_all(
            Msg::Heartbeat {
                term: self.term,
                commit: self.log.commit,
                stamp: now,
            },
            out,
        );
    }

    fn claim(&mut self, out: &mut OutBuf) {
        if !self.owns {
            self.owns = true;
            self.claim_at = None;
            out.push(Output::ClaimOutputs);
        }
    }

    pub fn step(&mut self, now_ms: u64, input: Input, out: &mut OutBuf) {
        if self.role == Role::Alone {
            return;
        }
        let now = now_ms;
        // A member that did not run for longer than the lease may have been
        // replaced meanwhile.  It lets go before it does anything else.
        let gap = now.saturating_sub(self.last_step);
        self.last_step = now;
        if self.role == Role::Leader && self.auto_takeover() && !self.forced && gap > self.lease() {
            self.lose_leadership(now, out);
        }
        match input {
            Input::Tick => self.on_tick(now, out),
            Input::Recv { from, msg } => self.on_recv(now, from, msg, out),
            Input::ArbiterSays { leader } => {
                self.arbiter = Some((leader, now));
                self.witness_lost = false;
                self.tally(now, out);
            }
            Input::FenceDone { member, ok } => {
                if self.role == Role::Leader && self.fence_pending == Some(member) {
                    self.fence_pending = None;
                    if ok && (self.n == 2 || self.forced) {
                        self.claim(out);
                    }
                }
            }
            Input::StepDown => {
                if self.role == Role::Leader {
                    self.lose_leadership(now, out);
                    self.elect_deadline = now + 2 * u64::from(self.cfg.timing.elect_max_ms);
                }
            }
            Input::ManualTakeover => self.on_manual(now, out),
            Input::Supply {
                to,
                prev_term,
                entry,
            } => {
                if self.role == Role::Leader && entry.index > 0 && self.idx(to).is_some() {
                    let msg = Msg::Append {
                        term: self.term,
                        prev_index: entry.index - 1,
                        prev_term,
                        commit: self.log.commit,
                        entry: Some(entry),
                    };
                    out.push(Output::Send { to, msg });
                }
            }
        }
    }

    fn on_manual(&mut self, now: u64, out: &mut OutBuf) {
        let heard = matches!(self.leader_heard_at, Some(t) if now.saturating_sub(t) < self.lease());
        if matches!(self.role, Role::Leader | Role::Witness)
            || heard
            || self.term >= crate::TERM_MAX
        {
            out.push(Output::Event(Event::TakeoverRefused));
            return;
        }
        self.term += 1;
        self.voted_for = Some(self.cfg.me);
        self.persist(out);
        self.votes = 1 << self.me_idx;
        self.pre_phase = false;
        self.become_leader(now, out);
        self.forced = true;
        if self.fence_pending.is_none() {
            self.claim(out);
        }
    }

    fn on_tick(&mut self, now: u64, out: &mut OutBuf) {
        if self.cfg.witness == WitnessKind::VendorArbiter && !self.witness_lost {
            let stale = match self.arbiter {
                Some((_, at)) => now.saturating_sub(at) > self.lease(),
                None => now > self.lease(),
            };
            if stale {
                self.witness_lost = true;
                out.push(Output::Event(Event::WitnessLost));
            }
        }
        let lease = self.lease();
        for (i, id) in self.others().collect::<Others>().iter() {
            let silent = match self.heard_at[i] {
                Some(t) => now.saturating_sub(t) > lease,
                None => false,
            };
            if silent && !self.lost[i] {
                self.lost[i] = true;
                out.push(Output::Event(Event::PeerLost(id)));
            } else if !silent && self.lost[i] {
                self.lost[i] = false;
                out.push(Output::Event(Event::PeerBack(id)));
            }
        }
        match self.role {
            Role::Leader => {
                let ok = self.lease_ok(now);
                if self.forced && ok {
                    self.forced = false;
                }
                if self.auto_takeover() && !self.forced && !ok {
                    self.lose_leadership(now, out);
                    return;
                }
                if !self.owns && matches!(self.claim_at, Some(t) if now >= t) {
                    self.claim(out);
                }
                if now >= self.next_heartbeat {
                    self.heartbeat(now, out);
                    // Every beat also carries the log position: it retries what a
                    // lost message left behind and tells a restarted member the
                    // commit index it forgot.
                    for (i, _) in self.others().collect::<Others>().iter() {
                        self.need_pending[i] = false;
                        self.send_append(i, out);
                    }
                }
            }
            Role::Follower | Role::Candidate => {
                if now >= self.elect_deadline {
                    self.start_prevote(now, out);
                }
            }
            Role::Witness | Role::Alone => {}
        }
    }

    fn on_recv(&mut self, now: u64, from: MemberId, msg: Msg, out: &mut OutBuf) {
        if from == self.cfg.me {
            // Two boards were flashed with the same member number.  The
            // wire layer never produces this (it refuses a frame from
            // "itself", or anyone could trigger it); the kernel feeds it
            // when a peer reports two live sessions for one number.
            if self.owns {
                self.owns = false;
                out.push(Output::ReleaseOutputs);
            }
            self.role = Role::Alone;
            self.leader = None;
            out.push(Output::Event(Event::DuplicateId));
            return;
        }
        let Some(i) = self.idx(from) else { return };
        if !msg.plausible() {
            return;
        }
        self.heard_at[i] = Some(now);
        let near = self.term.saturating_add(crate::TERM_JUMP_MAX);
        if msg.term() > near {
            // Too far ahead to follow in one step.  Move up by the limit,
            // with no vote and no ownership, and drop the rest: a member
            // with a blank store catches up over the next messages.
            if matches!(msg, Msg::Heartbeat { .. } | Msg::Append { .. }) {
                // A leader is alive: no manual takeover beside it.
                self.leader_heard_at = Some(now);
            }
            self.adopt_term(near, now, out);
            return;
        }
        match msg {
            Msg::Heartbeat { term, stamp, .. } => {
                if term < self.term {
                    let msg = Msg::HeartbeatAck {
                        term: self.term,
                        stamp,
                    };
                    out.push(Output::Send { to: from, msg });
                    return;
                }
                if !self.leader_contact(now, from, term, out) {
                    return;
                }
                let msg = Msg::HeartbeatAck {
                    term: self.term,
                    stamp,
                };
                out.push(Output::Send { to: from, msg });
            }
            Msg::HeartbeatAck { term, stamp } => {
                if term > self.term {
                    self.adopt_term(term, now, out);
                } else if self.role == Role::Leader
                    && term == self.term
                    && stamp <= now
                    && self.ack_stamp[i].is_none_or(|s| stamp > s)
                {
                    self.ack_stamp[i] = Some(stamp);
                }
            }
            Msg::VoteReq {
                term,
                pre,
                last_index,
                last_term,
            } => {
                let log_ok = self.up_to_date(last_index, last_term);
                self.on_vote_req(now, from, term, pre, log_ok, out);
            }
            Msg::Append {
                term,
                prev_index,
                prev_term,
                commit,
                entry,
            } => {
                if term < self.term {
                    let msg = Msg::AppendAck {
                        term: self.term,
                        index: 0,
                        ok: false,
                    };
                    out.push(Output::Send { to: from, msg });
                    return;
                }
                if self.leader_contact(now, from, term, out) {
                    self.on_append(from, prev_index, prev_term, commit, entry, out);
                }
            }
            Msg::AppendAck { term, index, ok } => {
                if term > self.term {
                    self.adopt_term(term, now, out);
                } else if self.role == Role::Leader && term == self.term {
                    self.on_append_ack(i, index, ok, out);
                }
            }
            Msg::VoteAck { term, granted, pre } => {
                if !granted {
                    if term > self.term {
                        self.adopt_term(term, now, out);
                    }
                    return;
                }
                let expect = if pre { self.term + 1 } else { self.term };
                if self.role == Role::Candidate && pre == self.pre_phase && term == expect {
                    self.votes |= 1 << i;
                    self.tally(now, out);
                }
            }
        }
    }

    /// A message from the leader of `term` (not lower than ours).  False
    /// when this member is itself the leader of that term, which a correct
    /// group cannot produce.
    fn leader_contact(&mut self, now: u64, from: MemberId, term: u64, out: &mut OutBuf) -> bool {
        if term > self.term {
            self.adopt_term(term, now, out);
        }
        if self.role == Role::Leader {
            return false;
        }
        if self.role == Role::Candidate {
            self.role = Role::Follower;
            self.pre_phase = false;
        }
        self.leader = Some(from);
        self.leader_heard_at = Some(now);
        self.reset_election(now);
        true
    }

    fn on_vote_req(
        &mut self,
        now: u64,
        from: MemberId,
        term: u64,
        pre: bool,
        log_ok: bool,
        out: &mut OutBuf,
    ) {
        let deny = |term: u64| Output::Send {
            to: from,
            msg: Msg::VoteAck {
                term,
                granted: false,
                pre,
            },
        };
        if term < self.term || (pre && term <= self.term) {
            // The asker is behind: the refusal tells it this member's term.
            out.push(deny(self.term));
            return;
        }
        if self.sticky(now) {
            // Refused only because a leader is alive.  The answer carries
            // the asker's own term, so it changes nothing there.
            out.push(deny(if pre { term - 1 } else { term }));
            return;
        }
        if pre {
            let msg = Msg::VoteAck {
                term: if log_ok { term } else { term - 1 },
                granted: log_ok,
                pre: true,
            };
            out.push(Output::Send { to: from, msg });
            return;
        }
        if term > self.term {
            self.adopt_term(term, now, out);
        }
        let granted = log_ok && self.voted_for.is_none_or(|v| v == from);
        if granted {
            self.voted_for = Some(from);
            self.persist(out);
            self.reset_election(now);
        }
        let msg = Msg::VoteAck {
            term: self.term,
            granted,
            pre: false,
        };
        out.push(Output::Send { to: from, msg });
    }
}

/// The other members, copied out so the state can be changed while walking
/// them.
struct Others {
    items: [(usize, MemberId); MAX_MEMBERS],
    len: usize,
}

impl Others {
    fn iter(&self) -> impl Iterator<Item = (usize, MemberId)> + '_ {
        self.items[..self.len].iter().copied()
    }
}

impl FromIterator<(usize, MemberId)> for Others {
    fn from_iter<T: IntoIterator<Item = (usize, MemberId)>>(iter: T) -> Self {
        let mut o = Others {
            items: [(0, MemberId(0)); MAX_MEMBERS],
            len: 0,
        };
        for it in iter {
            if o.len < MAX_MEMBERS {
                o.items[o.len] = it;
                o.len += 1;
            }
        }
        o
    }
}

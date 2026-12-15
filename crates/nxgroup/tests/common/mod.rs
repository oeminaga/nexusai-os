//! N-member simulator: one virtual clock, a directional link matrix, crash,
//! restart and stall.  Messages are delivered in the time step they are sent.
#![allow(dead_code)]

use nxgroup::*;

pub const STEP_MS: u64 = 10;

pub fn timing() -> Timing {
    Timing {
        heartbeat_ms: 100,
        lease_ms: 1000,
        elect_min_ms: 1500,
        elect_max_ms: 3000,
    }
}

pub struct Sim {
    pub cfgs: Vec<Config>,
    pub groups: Vec<Group>,
    pub persisted: Vec<Persisted>,
    pub alive: Vec<bool>,
    pub stalled_until: Vec<u64>,
    pub link: [[bool; MAX_MEMBERS]; MAX_MEMBERS],
    pub now: u64,
    pub seed: u64,
    /// Every output of every member, in order: (time, member index, output).
    pub trace: Vec<(u64, usize, Output)>,
    /// Members the sim resets when a `Fence` output names them.
    pub fence_works: bool,
    pub max_owners_seen: usize,
    queue: Vec<(usize, Input)>,
    /// Commit index each member has reported, in output order.
    commit_seen: Vec<u64>,
    /// Each member's stored log, as the kernel's file would hold it.
    pub stored: Vec<Vec<Entry>>,
    /// Every entry any member ever reported committed, by index.
    pub committed: std::collections::BTreeMap<u64, Entry>,
}

impl Sim {
    pub fn new(n: usize, witness: WitnessKind, has_fence: bool, seed: u64) -> Self {
        let mut members = [None; MAX_MEMBERS];
        for (i, m) in members.iter_mut().enumerate().take(n) {
            *m = Some(MemberId(i as u8 + 1));
        }
        let cfgs: Vec<Config> = (0..n)
            .map(|i| Config {
                me: MemberId(i as u8 + 1),
                members,
                witness,
                has_fence,
                timing: timing(),
                decl_hash: [7; 32],
            })
            .collect();
        let groups = cfgs
            .iter()
            .enumerate()
            .map(|(i, c)| Group::new(*c, Persisted::default(), seed ^ (i as u64 + 1), 0))
            .collect();
        Sim {
            cfgs,
            groups,
            persisted: vec![Persisted::default(); n],
            alive: vec![true; n],
            stalled_until: vec![0; n],
            link: [[true; MAX_MEMBERS]; MAX_MEMBERS],
            now: 0,
            seed,
            trace: Vec::new(),
            fence_works: true,
            max_owners_seen: 0,
            queue: Vec::new(),
            commit_seen: vec![0; n],
            stored: vec![Vec::new(); n],
            committed: Default::default(),
        }
    }

    pub fn n(&self) -> usize {
        self.groups.len()
    }

    fn idx(&self, id: MemberId) -> usize {
        id.0 as usize - 1
    }

    fn runs(&self, i: usize) -> bool {
        self.alive[i] && self.stalled_until[i] <= self.now
    }

    pub fn crash(&mut self, i: usize) {
        self.alive[i] = false;
    }

    pub fn restart(&mut self, i: usize) {
        self.alive[i] = true;
        self.stalled_until[i] = 0;
        self.groups[i] = Group::new(
            self.cfgs[i],
            self.persisted[i],
            self.seed ^ (i as u64 + 1) ^ self.now,
            self.now,
        );
        for e in self.stored[i].clone() {
            assert!(self.groups[i].load_entry(e));
        }
        self.groups[i].restore_commit(self.commit_seen[i]);
    }

    pub fn propose(&mut self, i: usize, kind: EntryKind, body: &[u8]) -> Result<u64, ProposeError> {
        let mut out = OutBuf::new();
        let r = self.groups[i].propose(self.now, kind, body, &mut out);
        self.deliver(i, &out);
        r
    }

    pub fn stall(&mut self, i: usize, ms: u64) {
        self.stalled_until[i] = self.now + ms;
    }

    pub fn cut(&mut self, a: usize, b: usize) {
        self.link[a][b] = false;
        self.link[b][a] = false;
    }

    pub fn heal(&mut self) {
        self.link = [[true; MAX_MEMBERS]; MAX_MEMBERS];
    }

    /// Feed one input to one member and deliver everything it causes.
    pub fn input(&mut self, i: usize, input: Input) {
        self.queue.insert(0, (i, input));
        self.drain();
    }

    fn deliver(&mut self, m: usize, out: &OutBuf) {
        assert_eq!(out.dropped(), 0, "output buffer overflow");
        self.handle(m, out);
        self.drain();
    }

    fn drain(&mut self) {
        let mut guard = 0;
        while let Some((m, inp)) = self.queue.pop() {
            guard += 1;
            assert!(guard < 100_000, "message storm");
            if !self.runs(m) {
                continue;
            }
            let mut out = OutBuf::new();
            self.groups[m].step(self.now, inp, &mut out);
            assert_eq!(out.dropped(), 0, "output buffer overflow");
            self.handle(m, &out);
        }
    }

    fn handle(&mut self, m: usize, out: &OutBuf) {
        for o in out.iter() {
            self.trace.push((self.now, m, o));
            match o {
                Output::Send { to, msg } => {
                    let t = self.idx(to);
                    if self.link[m][t] {
                        let from = self.cfgs[m].me;
                        self.queue.insert(0, (t, Input::Recv { from, msg }));
                    }
                }
                Output::Persist(p) => self.persisted[m] = p,
                Output::Fence { member } => {
                    let t = self.idx(member);
                    if self.fence_works {
                        self.alive[t] = false;
                    }
                    let ok = self.fence_works;
                    self.queue.insert(0, (m, Input::FenceDone { member, ok }));
                }
                Output::StoreEntry(e) => {
                    assert_eq!(
                        e.index as usize,
                        self.stored[m].len() + 1,
                        "gap in stored log"
                    );
                    self.stored[m].push(e);
                }
                Output::TruncateTo(index) => {
                    assert!(index >= self.commit_seen[m], "truncated a committed entry");
                    self.stored[m].truncate(index as usize);
                }
                Output::Committed(index) => {
                    assert!(index > self.commit_seen[m], "commit index went back");
                    self.commit_seen[m] = index;
                    for i in 1..=index {
                        let e = self.stored[m][i as usize - 1];
                        let first = *self.committed.entry(i).or_insert(e);
                        assert_eq!(first, e, "members disagree on committed entry {i}");
                    }
                }
                Output::NeedEntry { to, index } => {
                    let e = self.stored[m][index as usize - 1];
                    let prev_term = if index > 1 {
                        self.stored[m][index as usize - 2].term
                    } else {
                        0
                    };
                    self.queue.insert(
                        0,
                        (
                            m,
                            Input::Supply {
                                to,
                                prev_term,
                                entry: e,
                            },
                        ),
                    );
                }
                _ => {}
            }
        }
        self.check_owners();
    }

    /// A stalled member still drives its outputs; a crashed one does not.
    pub fn owners(&self) -> Vec<usize> {
        (0..self.n())
            .filter(|&i| self.alive[i] && self.groups[i].owns_outputs())
            .collect()
    }

    fn check_owners(&mut self) {
        let n = self.owners().len();
        if n > self.max_owners_seen {
            self.max_owners_seen = n;
        }
    }

    pub fn tick(&mut self) {
        self.now += STEP_MS;
        for i in 0..self.n() {
            self.input(i, Input::Tick);
        }
    }

    pub fn run(&mut self, ms: u64) {
        let end = self.now + ms;
        while self.now < end {
            self.tick();
        }
    }

    pub fn leaders(&self) -> Vec<usize> {
        (0..self.n())
            .filter(|&i| self.alive[i] && self.groups[i].role() == Role::Leader)
            .collect()
    }

    pub fn events(&self, want: Event) -> usize {
        self.trace
            .iter()
            .filter(|(_, _, o)| matches!(o, Output::Event(e) if *e == want))
            .count()
    }
}

pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

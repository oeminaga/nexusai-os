//! Redundancy group service (2026-12-09, feature `redundancy-group`): the
//! glue around the `nxgroup` state machine.  Spec
//! `docs/superpowers/specs/2026-12-09-redundancy-group-design.md`.
//!
//! WHAT IT DOES — N devices built from one signed declaration agree on ONE
//! leader, and only the leader owns the outputs (service address, medical
//! listeners, display).  An availability feature: identical members fail
//! together on a repeatable bug, and the safety MCU stays the alarm
//! authority.  Never describe it as "fault-free" or "fail-safe".
//!
//! WHICH MEMBER — the declared member whose address is one of this
//! device's own (`group_store::member_for_address`).  One image serves every
//! board; a device on no member address is `alone` and owns nothing.
//!
//! FILE WRITES — the pump runs from every origin, including the inference
//! callback and client waits, which sit inside FS calls (EFS2 has no lock).
//! Messages go out at once so a leader keeps its lease through a long
//! inference.  But a vote must not leave before the vote is on disk: from
//! an origin that may not write, the first output that needs the disk and
//! EVERYTHING after it is held, in order, until the next main-loop pass.
//! Releasing the outputs is never held (letting go early is always safe);
//! claiming them is, when something before it is held.
//!
//! CONCURRENCY — `try_lock` only; a contended lock skips the pass.  Audit
//! rows are queued and written from the main loop.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use nxgroup::decl::{Decl, DeclError};
use nxgroup::{Event, Group, Input, MemberId, OutBuf, Output, Role, WitnessKind};
use spin::Mutex;

use super::audit::{audit_log, AuditAction, AuditResult};
use super::group_store as store;
use super::svc_policy::PumpOrigin;

static DECL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/group_decl.bin"));

const DIR: &str = "/etc/agentic/group";
const STATE_PATH: &str = "/etc/agentic/group/state.bin";
const LOG_PATH: &str = "/etc/agentic/group/log.bin";
/// Most stored log read back at once (about 2,600 records).
const LOG_READ_MAX: usize = 320 * 1024;
const HELD_MAX: usize = 256;
const AUDIT_MAX: usize = 64;
const RECENT_MAX: usize = 8;

/// True while this device owns the outputs.  Read lock-free by listeners
/// and the display (Task 8).
static OWNS: AtomicBool = AtomicBool::new(false);
/// 0 no group in this image, 1 group configured.
static CONFIGURED: AtomicU8 = AtomicU8::new(0);
static PUMPING: AtomicBool = AtomicBool::new(false);

struct Svc {
    decl: Result<Decl<'static>, DeclError>,
    decl_hash: [u8; 32],
    me: Option<MemberId>,
    group: Option<Group>,
    /// Outputs waiting for a main-loop pass (see FILE WRITES).
    held: VecDeque<Output>,
    /// Inputs produced while carrying out outputs (`Supply`, `FenceDone`).
    inputs: VecDeque<Input>,
    audit: VecDeque<(&'static str, AuditResult, u32)>,
    recent: VecDeque<String>,
    stored_commit: u64,
    state_write_failed: bool,
    log_damaged: bool,
    held_dropped: u32,
    unsent: u32,
    net: Option<super::group_net::Net>,
    /// Lines to the other board(s) (Task 7); `NoPeerHw` when none declared.
    hw: Option<alloc::boxed::Box<dyn super::group_peer_hw::PeerHw>>,
    /// Each member's alive line as last read (`None` = no line), status only.
    peer_alive: [Option<bool>; nxgroup::MAX_MEMBERS],
    no_key: bool,
    /// `net::address_conflicts()` already accounted for (duplicate member).
    conflicts_seen: u32,
    /// Monotonic time each member was last heard (status only).
    heard_at: [Option<u64>; nxgroup::MAX_MEMBERS],
}

static SVC: Mutex<Option<Svc>> = Mutex::new(None);

fn safe_origin(o: PumpOrigin) -> bool {
    matches!(
        o,
        PumpOrigin::MainLoop | PumpOrigin::GuiEventLoop | PumpOrigin::PythonVmHook
    )
}

/// May this device serve the outputs a group would own?  True when the
/// image has no group (a lone device serves as before).
pub fn may_serve() -> bool {
    CONFIGURED.load(Ordering::Acquire) == 0 || OWNS.load(Ordering::Acquire)
}

pub fn configured() -> bool {
    CONFIGURED.load(Ordering::Acquire) != 0
}

// Leader-owned outputs (Task 8).  Atomics only: the net stack asks from its
// receive path and the window manager from its draw path, neither may take
// the service lock.
/// The declaration's listener ports, as `nxgroup::decl::LISTENER_*` bits.
static LISTENERS: AtomicU8 = AtomicU8::new(0);
/// The service address (big-endian u32), 0 = none declared.
static SERVICE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// What the screen says (`screen_notice`): 0 nothing, 1 standby,
/// 2 degraded (owner with a member down), 3 alone.
static NOTICE: AtomicU8 = AtomicU8::new(0);

/// The well-known port of each listener bit (fhir.rs, mllpd.rs,
/// dicom_scp.rs, ieee11073d.rs).
const LISTENER_PORTS: [(u8, u16); 4] = [
    (nxgroup::decl::LISTENER_FHIR, 8443),
    (nxgroup::decl::LISTENER_MLLP, 2575),
    (nxgroup::decl::LISTENER_DICOM, 11112),
    (nxgroup::decl::LISTENER_11073, 11073),
];

/// A new TCP connection the net stack must not accept: this member does
/// not own the outputs and the connection is for a group listener or the
/// service address.  False on an image with no group.
pub fn refuses_connection(port: u16, dst_ip: [u8; 4]) -> bool {
    if !configured() || OWNS.load(Ordering::Acquire) {
        return false;
    }
    let mask = LISTENERS.load(Ordering::Acquire);
    let listener = LISTENER_PORTS
        .iter()
        .any(|(bit, p)| mask & bit != 0 && *p == port);
    let svc = SERVICE.load(Ordering::Acquire);
    listener || (svc != 0 && u32::from_be_bytes(dst_ip) == svc)
}

/// The group notice for the screen chrome, `None` when there is nothing to
/// say (no group, or the owner with every member heard).
pub fn screen_notice() -> Option<&'static str> {
    match NOTICE.load(Ordering::Acquire) {
        1 => Some("STANDBY - ANOTHER MEMBER HAS THE OUTPUTS"),
        2 => Some("REDUNDANCY DEGRADED - A MEMBER IS DOWN"),
        3 => Some("NOT IN THE GROUP - OUTPUTS OFF"),
        _ => None,
    }
}

/// Boot, after the filesystem is mounted.  An image with no declaration
/// does nothing at all.
pub fn boot_init() {
    if DECL.is_empty() {
        return;
    }
    CONFIGURED.store(1, Ordering::Release);
    NOTICE.store(3, Ordering::Release);
    let decl = Decl::parse(DECL);
    if let Ok(d) = decl {
        let o = d.outputs();
        LISTENERS.store(o.listeners, Ordering::Release);
        SERVICE.store(u32::from_be_bytes(o.service_ipv4), Ordering::Release);
    }
    let svc = Svc {
        decl,
        decl_hash: super::crypto::sha256(DECL),
        me: None,
        group: None,
        held: VecDeque::new(),
        inputs: VecDeque::new(),
        audit: VecDeque::new(),
        recent: VecDeque::new(),
        stored_commit: 0,
        state_write_failed: false,
        log_damaged: false,
        held_dropped: 0,
        unsent: 0,
        net: None,
        hw: None,
        peer_alive: [None; nxgroup::MAX_MEMBERS],
        no_key: false,
        conflicts_seen: 0,
        heard_at: [None; nxgroup::MAX_MEMBERS],
    };
    if let Err(e) = svc.decl {
        let mut svc = svc;
        svc.note(format!("declaration refused ({})", code(e)));
        svc.queue_audit("alone", AuditResult::Failure, 2);
        *SVC.lock() = Some(svc);
        return;
    }
    *SVC.lock() = Some(svc);
}

fn code(e: DeclError) -> &'static str {
    match e {
        DeclError::GR01Magic => "GR01",
        DeclError::GR02Version => "GR02",
        DeclError::GR03Truncated => "GR03",
        DeclError::GR04MemberCount => "GR04",
        DeclError::GR05DuplicateId => "GR05",
        DeclError::GR06UnknownMe => "GR06",
        DeclError::GR07WitnessUnsupported => "GR07",
        DeclError::GR08SharedStorageNoFence => "GR08",
        DeclError::GR09Timing => "GR09",
        DeclError::GR10SliceUnsupported => "GR10",
    }
}

/// One pass.  Cheap when nothing is configured.
pub fn pump(origin: PumpOrigin) {
    if !configured() {
        return;
    }
    if PUMPING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    if let Some(mut guard) = SVC.try_lock() {
        if let Some(svc) = guard.as_mut() {
            svc.pass(super::wallclock::monotonic_ms(), safe_origin(origin));
        }
    }
    PUMPING.store(false, Ordering::Release);
}

impl Svc {
    fn note(&mut self, line: String) {
        if self.recent.len() >= RECENT_MAX {
            self.recent.pop_front();
        }
        let t = super::wallclock::monotonic_ms() / 1000;
        self.recent.push_back(format!("{t:>6}s {line}"));
    }

    fn queue_audit(&mut self, resource: &'static str, r: AuditResult, data: u32) {
        if self.audit.len() < AUDIT_MAX {
            self.audit.push_back((resource, r, data));
        }
    }

    fn pass(&mut self, now: u64, may_write: bool) {
        let Ok(decl) = self.decl else {
            if may_write {
                self.flush_audit();
            }
            return;
        };
        self.resolve_member(&decl, now, may_write);
        if may_write {
            self.flush_held();
        }
        if self.group.is_some() {
            let mut got = Vec::new();
            if let Some(net) = self.net.as_mut() {
                net.receive(&mut got);
            }
            for (from, msg) in got {
                self.step(now, Input::Recv { from, msg }, may_write);
            }
            // Final review C2: two boards flashed with the same member
            // share its address; the RFC 5227 probe refuses the second in
            // the usual case.  A conflict seen later is ADVISORY only: ARP
            // is unauthenticated, so acting on it (leaving the group) would
            // let any host on the LAN take the leader out with one forged
            // frame (security review 2026-12-09).  It is reported, never
            // acted on; detection over the authenticated transport is a
            // follow-up.
            let conflicts = super::net::address_conflicts();
            if conflicts > self.conflicts_seen {
                self.conflicts_seen = conflicts;
                self.note(String::from(
                    "WARNING: another host claims this member's address (duplicate member or a forged ARP); not acted on",
                ));
                self.queue_audit("duplicate-id", AuditResult::Failure, conflicts);
            }
            let mut verdict = None;
            if let Some(hw) = self.hw.as_mut() {
                hw.poll();
                verdict = hw.arbiter();
                for i in 0..decl.member_count() {
                    if let Some(m) = decl.member(i) {
                        self.peer_alive[i] = hw.peer_alive(m.id);
                    }
                }
            }
            if let Some(leader) = verdict {
                self.step(now, Input::ArbiterSays { leader }, may_write);
            }
            self.step(now, Input::Tick, may_write);
            while let Some(i) = self.inputs.pop_front() {
                self.step(now, i, may_write);
            }
        }
        if may_write {
            self.flush_audit();
        }
        self.update_notice();
    }

    fn update_notice(&self) {
        let n = match self.group.as_ref() {
            None => 3,
            Some(_) if !OWNS.load(Ordering::Acquire) => 1,
            Some(g) => {
                let down = self.decl.ok().is_some_and(|d| {
                    (0..d.member_count())
                        .filter_map(|i| d.member(i))
                        .any(|m| Some(m.id) != self.me && g.member_lost(m.id))
                });
                if down {
                    2
                } else {
                    0
                }
            }
        };
        NOTICE.store(n, Ordering::Release);
    }

    fn resolve_member(&mut self, decl: &Decl<'static>, now: u64, may_write: bool) {
        let want = store::member_for_address(decl, super::net::our_ip());
        if want == self.me && (self.group.is_some() || want.is_none()) {
            return;
        }
        if self.me.is_some() && want != self.me {
            // The device moved off its member address: let go at once.
            self.release_now();
            self.group = None;
            if let Some(n) = self.net.take() {
                n.close();
            }
            self.held.clear();
            self.note(String::from("left the group (address changed)"));
            self.queue_audit("alone", AuditResult::Success, 1);
            self.me = None;
        }
        let Some(me) = want else { return };
        if !may_write {
            return; // loading the stored state reads files
        }
        let Ok(cfg) = decl.config_for(me, self.decl_hash) else {
            return;
        };
        // No group key = this device cannot speak for its member.  It stays
        // out (owns nothing) and says why; checked again on every pass.
        let Some(net) = super::group_net::Net::open(decl, me, self.decl_hash) else {
            if !self.no_key {
                self.no_key = true;
                self.note(format!(
                    "member {} by address, but no group key is set (group key)",
                    me.0
                ));
            }
            return;
        };
        self.no_key = false;
        self.net = Some(net);
        self.hw = Some(make_peer_hw(decl, me));
        self.conflicts_seen = super::net::address_conflicts();
        let mut buf = [0u8; store::STATE_LEN];
        // Fail closed (security review 2026-12-09): only a MISSING file is a
        // fresh member.  A file that cannot be read or decoded could hold a
        // vote of this term - voting again from term 0 could elect two
        // leaders - so the member stays silent (`state_write_failed`).
        let state = match super::fs::read_file_path(STATE_PATH, &mut buf) {
            Ok(n) => match store::decode_state(&buf[..n]) {
                Some(st) => Some(st),
                None => {
                    self.state_unreadable("vote");
                    None
                }
            },
            Err(super::fs::FsError::NotFound) => None,
            Err(_) => {
                self.state_unreadable("vote");
                None
            }
        };
        let (persisted, commit) = state.unwrap_or_default();
        let seed = super::crypto::random_bytes(8)
            .iter()
            .fold(now, |a, b| a.rotate_left(8) ^ u64::from(*b));
        let mut g = Group::new(cfg, persisted, seed, now);
        let Some((entries, damaged)) = read_log() else {
            self.state_unreadable("log");
            return;
        };
        let mut loaded = 0u64;
        for e in entries {
            if !g.load_entry(e) {
                break;
            }
            loaded = e.index;
        }
        if damaged {
            self.log_damaged = true;
            self.note(format!(
                "stored group log damaged after entry {loaded}; the leader resends the rest"
            ));
            self.queue_audit("log-damaged", AuditResult::Failure, loaded as u32);
            if !rewrite_log_prefix(loaded) {
                self.state_unreadable("log");
            }
        }
        g.restore_commit(commit.min(loaded));
        self.stored_commit = commit.min(loaded);
        self.group = Some(g);
        self.me = Some(me);
        self.note(format!("joined as member {}", me.0));
    }

    fn step(&mut self, now: u64, input: Input, may_write: bool) {
        let Some(g) = self.group.as_mut() else { return };
        let mut out = OutBuf::new();
        g.step(now, input, &mut out);
        if let Input::Recv { from, .. } = input {
            if let Some(i) = self.index_of(from) {
                self.heard_at[i] = Some(now);
            }
        }
        for o in out.iter() {
            self.carry(o, now, may_write);
        }
    }

    fn index_of(&self, id: MemberId) -> Option<usize> {
        let d = self.decl.ok()?;
        (0..d.member_count()).find(|&i| d.member(i).is_some_and(|m| m.id == id))
    }

    fn hold(&mut self, o: Output) {
        if self.held.len() < HELD_MAX {
            self.held.push_back(o);
        } else {
            // Final review I1: a dropped output may be a Persist whose vote
            // a LATER send would carry - stop voting rather than risk it.
            self.held_dropped = self.held_dropped.saturating_add(1);
            if Self::needs_disk(&o) {
                self.state_write_failed = true;
                self.queue_audit("state-write-failed", AuditResult::Failure, 3);
            }
        }
    }

    fn needs_disk(o: &Output) -> bool {
        matches!(
            o,
            Output::Persist(_)
                | Output::StoreEntry(_)
                | Output::TruncateTo(_)
                | Output::Committed(_)
                | Output::NeedEntry { .. }
        )
    }

    fn carry(&mut self, o: Output, now: u64, may_write: bool) {
        if let Output::ReleaseOutputs = o {
            store::drop_stale_on_release(&mut self.held);
            self.release_now();
            return;
        }
        if let Output::Event(e) = o {
            self.event(e);
            return;
        }
        if !self.held.is_empty() || (!may_write && Self::needs_disk(&o)) {
            self.hold(o);
            return;
        }
        self.apply(o, now);
    }

    fn flush_held(&mut self) {
        let now = super::wallclock::monotonic_ms();
        while let Some(o) = self.held.pop_front() {
            self.apply(o, now);
        }
    }

    /// Carry out one output, in order.  Only from a writing origin when it
    /// needs the disk (`carry` sees to that).
    fn apply(&mut self, o: Output, _now: u64) {
        match o {
            Output::Send { to, msg } => {
                if self.state_write_failed {
                    // The write before it failed: nothing may follow it out.
                    return;
                }
                if !self.net.as_mut().is_some_and(|n| n.send(to, &msg)) {
                    self.unsent = self.unsent.saturating_add(1);
                }
            }
            Output::Persist(p) => {
                let bytes = store::encode_state(p, self.stored_commit);
                self.state_write_failed = write_state(&bytes).is_err();
                if self.state_write_failed {
                    self.note(String::from(
                        "could not save the vote: not voting until it can",
                    ));
                    self.queue_audit("state-write-failed", AuditResult::Failure, 0);
                }
            }
            Output::StoreEntry(e) => {
                let rec = store::encode_entry(&e);
                // `append_file_path` refuses a missing file (QEMU 2026-12-09:
                // the first entry of a fresh member failed, the leader then
                // sent nothing and the group never settled) - create it.
                let r = match super::fs::append_file_path(LOG_PATH, &rec) {
                    Err(super::fs::FsError::NotFound) => {
                        let _ = super::fs::create_dir_path("/etc");
                        let _ = super::fs::create_dir_path("/etc/agentic");
                        let _ = super::fs::create_dir_path(DIR);
                        super::fs::upsert_file_path(LOG_PATH, &rec).map(|_| ())
                    }
                    r => r,
                };
                if r.is_err() {
                    self.state_write_failed = true;
                    self.queue_audit("state-write-failed", AuditResult::Failure, 1);
                }
            }
            Output::TruncateTo(index) => {
                if !rewrite_log_prefix(index) {
                    self.state_write_failed = true;
                    self.queue_audit("state-write-failed", AuditResult::Failure, 2);
                }
            }
            Output::Committed(index) => {
                self.stored_commit = index;
                if let Some(g) = self.group.as_ref() {
                    // Term and vote come from the group so a commit write
                    // never rolls the vote back.
                    let p = nxgroup::Persisted {
                        term: g.term(),
                        voted_for: g.voted_for(),
                    };
                    if write_state(&store::encode_state(p, index)).is_err() {
                        // Final review I2: the vote is in this file too.
                        self.state_write_failed = true;
                        self.queue_audit("state-write-failed", AuditResult::Failure, 4);
                    }
                }
            }
            Output::NeedEntry { to, index } => {
                let (entries, _) = read_log().unwrap_or_default();
                let i = index as usize;
                if i >= 1 && i <= entries.len() {
                    let prev_term = if i > 1 { entries[i - 2].term } else { 0 };
                    self.inputs.push_back(Input::Supply {
                        to,
                        prev_term,
                        entry: entries[i - 1],
                    });
                }
            }
            Output::ClaimOutputs => {
                // Final review C1: only while the protocol still says this
                // member is the leader that owns them (a claim held across a
                // release must never take the outputs back).
                if !self
                    .group
                    .as_ref()
                    .is_some_and(|g| g.role() == Role::Leader && g.owns_outputs())
                {
                    self.note(String::from("stale claim ignored"));
                    return;
                }
                if let Some(Err(e)) = self.hw.as_mut().map(|h| h.claim_outputs()) {
                    // The select line did not follow: owning outputs this
                    // board cannot drive is worse than a new election.
                    self.note(format!("could not take the outputs ({e:?}): stepping down"));
                    self.queue_audit("claim-failed", AuditResult::Failure, 0);
                    self.inputs.push_back(Input::StepDown);
                    return;
                }
                OWNS.store(true, Ordering::Release);
                let svc = SERVICE.load(Ordering::Acquire);
                if svc != 0 {
                    super::net::set_service_ip(Some(svc.to_be_bytes()));
                }
                let term = self.group.as_ref().map_or(0, Group::term);
                self.note(format!("claimed the outputs (term {term})"));
                self.queue_audit("claim", AuditResult::Success, term as u32);
            }
            Output::Fence { member } => {
                // No line (or no confirmation): the fence failed and the new
                // leader waits out the old lease instead.
                let ok = self
                    .hw
                    .as_mut()
                    .is_some_and(|h| h.fence_peer(member).is_ok());
                self.note(format!(
                    "fence of member {}: {}",
                    member.0,
                    if ok {
                        "confirmed"
                    } else {
                        "not confirmed, waiting out its lease"
                    }
                ));
                let r = if ok {
                    AuditResult::Success
                } else {
                    AuditResult::Failure
                };
                self.queue_audit("fence", r, u32::from(member.0) | (u32::from(ok) << 8));
                self.inputs.push_back(Input::FenceDone { member, ok });
            }
            Output::ReleaseOutputs | Output::Event(_) => {}
        }
    }

    fn state_unreadable(&mut self, what: &str) {
        self.state_write_failed = true;
        self.note(format!("the stored {what} cannot be read: not voting"));
        self.queue_audit("state-read-failed", AuditResult::Failure, 0);
    }

    fn release_now(&mut self) {
        // The address goes first: from here on no new connection lands here.
        super::net::set_service_ip(None);
        if let Some(h) = self.hw.as_mut() {
            h.release_outputs();
        }
        if OWNS.swap(false, Ordering::AcqRel) {
            // Sessions opened while owning end now, not when the client
            // gives up (security review 2026-12-09).
            super::net::group_reset_connections();
            self.note(String::from("released the outputs"));
            self.queue_audit("release", AuditResult::Success, 0);
        }
    }

    fn event(&mut self, e: Event) {
        let term = self.group.as_ref().map_or(0, Group::term) as u32;
        let (res, line): (&'static str, String) = match e {
            Event::BecameLeader => ("leader", format!("became leader (term {term})")),
            Event::LostLeadership => ("stepdown", String::from("no longer leader")),
            Event::PeerLost(m) => ("peer-lost", format!("member {} not heard", m.0)),
            Event::PeerBack(m) => ("peer-back", format!("member {} heard again", m.0)),
            Event::DuplicateId => (
                "duplicate-id",
                String::from("another device uses this member number: left the group"),
            ),
            Event::WitnessLost => (
                "witness-lost",
                String::from("arbiter silent: automatic takeover suspended"),
            ),
            Event::TakeoverRefused => (
                "refused",
                String::from("takeover refused: the leader is still heard"),
            ),
            Event::LogStalled => (
                "log-damaged",
                String::from("group log stalled: waiting for a member to catch up"),
            ),
        };
        let data = match e {
            Event::PeerLost(m) | Event::PeerBack(m) => u32::from(m.0),
            Event::TakeoverRefused => 4,
            _ => term,
        };
        self.note(line);
        self.queue_audit(res, AuditResult::Success, data);
    }

    fn flush_audit(&mut self) {
        while let Some((res, r, data)) = self.audit.pop_front() {
            audit_log(0, AuditAction::Redundancy, resource(res), r, data);
        }
    }
}

/// `audit_log` takes a static resource; the names are fixed.
fn resource(event: &'static str) -> &'static str {
    match event {
        "leader" => "group/leader",
        "claim" => "group/claim",
        "release" => "group/release",
        "stepdown" => "group/stepdown",
        "takeover" => "group/takeover",
        "refused" => "group/refused",
        "fence" => "group/fence",
        "peer-lost" => "group/peer-lost",
        "peer-back" => "group/peer-back",
        "duplicate-id" => "group/duplicate-id",
        "witness-lost" => "group/witness-lost",
        "log-damaged" => "group/log-damaged",
        "state-write-failed" => "group/state-write-failed",
        "state-read-failed" => "group/state-read-failed",
        "claim-failed" => "group/claim-failed",
        "key" => "group/key",
        _ => "group/alone",
    }
}

fn write_state(bytes: &[u8]) -> Result<(), super::fs::FsError> {
    let _ = super::fs::create_dir_path("/etc");
    let _ = super::fs::create_dir_path("/etc/agentic");
    let _ = super::fs::create_dir_path(DIR);
    super::fs::upsert_file_path(STATE_PATH, bytes).map(|_| ())
}

/// `None` = the log exists but could not be read: never mistaken for an
/// empty log (that would let a member vote with entries forgotten).
fn read_log() -> Option<(Vec<nxgroup::Entry>, bool)> {
    let mut buf = alloc::vec![0u8; LOG_READ_MAX];
    match super::fs::read_file_path(LOG_PATH, &mut buf) {
        Ok(n) => Some(store::decode_log(&buf[..n])),
        Err(super::fs::FsError::NotFound) => Some((Vec::new(), false)),
        Err(_) => None,
    }
}

/// Never writes when the read failed: a failed read rewritten as an empty
/// prefix would erase the log.
fn rewrite_log_prefix(keep: u64) -> bool {
    let mut buf = alloc::vec![0u8; LOG_READ_MAX];
    let n = match super::fs::read_file_path(LOG_PATH, &mut buf) {
        Ok(n) => n,
        Err(super::fs::FsError::NotFound) => 0,
        Err(_) => return false,
    };
    let keep_bytes = (keep as usize * store::RECORD_LEN).min(n);
    super::fs::upsert_file_path(LOG_PATH, &buf[..keep_bytes]).is_ok()
}

// ── Status and console ──────────────────────────────────────────────────

fn ip(a: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", a[0], a[1], a[2], a[3])
}

pub fn status_lines(out: &mut Vec<String>) {
    if !configured() {
        out.push(String::from("group: this image has no redundancy group"));
        return;
    }
    let Some(guard) = SVC.try_lock() else {
        out.push(String::from("group: busy, try again"));
        return;
    };
    let Some(s) = guard.as_ref() else {
        out.push(String::from("group: not started"));
        return;
    };
    let d = match s.decl {
        Ok(d) => d,
        Err(e) => {
            out.push(format!(
                "group: declaration refused ({}) - this device is not in any group",
                code(e)
            ));
            out.push(String::from("outputs: not owned"));
            return;
        }
    };
    let witness = match d.witness() {
        WitnessKind::None => String::from("none"),
        WitnessKind::VendorArbiter => String::from("vendor arbiter"),
        WitnessKind::Member(m) => format!("member {}", m.0),
    };
    out.push(format!(
        "group {}: {} members, witness {witness}",
        d.group(),
        d.member_count()
    ));
    let now = super::wallclock::monotonic_ms();
    match (s.me, s.group.as_ref()) {
        (Some(me), Some(g)) => {
            out.push(format!("member: {} (this device)", me.0));
            out.push(format!(
                "role: {}",
                store::status_role_word(g.role(), OWNS.load(Ordering::Acquire))
            ));
            out.push(format!("term: {}", g.term()));
            out.push(match g.leader() {
                Some(l) if l == me => format!("leader: member {} (this device)", l.0),
                Some(l) => format!("leader: member {}", l.0),
                None => String::from("leader: none"),
            });
            if g.auto_takeover() {
                out.push(String::from("automatic takeover: on"));
            } else {
                out.push(String::from(
                    "automatic takeover: off (two members, no witness: manual takeover only)",
                ));
            }
            for i in 0..d.member_count() {
                let Some(m) = d.member(i) else { continue };
                if m.id == me {
                    continue;
                }
                let line = match s.heard_at[i] {
                    None if s.peer_alive[i] == Some(true) => String::from(
                        "not heard on Ethernet, peer alive (no election from this alone)",
                    ),
                    None => String::from("not heard"),
                    Some(t) if g.member_lost(m.id) && s.peer_alive[i] == Some(true) => format!(
                        "link lost, peer alive (last heard {} ms ago; no election from this alone)",
                        now.saturating_sub(t)
                    ),
                    Some(t) if g.member_lost(m.id) => {
                        format!("LOST (last heard {} ms ago)", now.saturating_sub(t))
                    }
                    Some(t) => format!("heard {} ms ago", now.saturating_sub(t)),
                };
                out.push(format!("member {}: {line}", m.id.0));
            }
            if let Some(h) = s.hw.as_ref() {
                out.push(format!("peer hardware: {}", h.name()));
            }
            out.push(format!(
                "log: committed {} of {}",
                g.commit_index(),
                g.last_index()
            ));
        }
        _ => {
            let addr = super::net::our_ip();
            match store::member_for_address(&d, addr) {
                Some(m) if s.no_key => out.push(format!(
                    "role: alone (member {} by address, but no group key: group key <64 hex> --by ...)",
                    m.0
                )),
                _ => out.push(format!(
                    "role: alone (this device's address {} is not a member)",
                    ip(addr)
                )),
            }
        }
    }
    out.push(String::from(if OWNS.load(Ordering::Acquire) {
        "outputs: owned"
    } else {
        "outputs: not owned"
    }));
    if let Some(n) = screen_notice() {
        out.push(format!("screen notice: {n}"));
    }
    let refused = super::net::group_syn_refused();
    if refused > 0 {
        out.push(format!("connections refused while not owning: {refused}"));
    }
    let reset = super::net::group_conn_reset();
    if reset > 0 {
        out.push(format!("connections reset on release: {reset}"));
    }
    if s.state_write_failed {
        out.push(String::from(
            "WARNING: the vote could not be saved; this member does not vote",
        ));
    }
    if s.log_damaged {
        out.push(String::from(
            "note: the stored group log was damaged and cut back",
        ));
    }
    if let Some(n) = s.net.as_ref() {
        let c = n.counters;
        out.push(format!(
            "frames: sent {} received {} | refused: tag {} replay {} stale {} declaration {} address {} other {} | send failed {} rx dropped {}",
            c.sent,
            c.received,
            c.tag,
            c.replay,
            c.stale,
            c.decl_mismatch,
            c.wrong_address,
            c.bad + c.not_for_me,
            c.send_failed,
            super::group_net::rx_dropped()
        ));
    }
    if s.held_dropped > 0 || s.unsent > 0 {
        out.push(format!(
            "counters: held-dropped {} unsent {}",
            s.held_dropped, s.unsent
        ));
    }
    for r in &s.recent {
        out.push(format!("  {r}"));
    }
    out.push(String::from(
        "note: tolerates one member failure of the declared kinds; identical software fails together on a repeatable bug",
    ));
}

pub fn log_lines(out: &mut Vec<String>) {
    let Some((entries, damaged)) = read_log() else {
        out.push(String::from("group log: the stored log cannot be read"));
        return;
    };
    let commit = SVC
        .try_lock()
        .and_then(|g| g.as_ref().map(|s| s.stored_commit))
        .unwrap_or(0);
    if entries.is_empty() {
        out.push(String::from("group log: empty"));
    }
    for e in entries.iter().rev().take(40).rev() {
        let kind = match e.kind {
            nxgroup::EntryKind::RoleChange => format!(
                "leader is member {}",
                e.body().first().copied().unwrap_or(0)
            ),
            nxgroup::EntryKind::Fence => String::from("fence"),
            nxgroup::EntryKind::Config => format!("config ({} bytes)", e.len),
            nxgroup::EntryKind::AuditHead => String::from("audit chain head"),
        };
        let mark = if e.index <= commit { ' ' } else { '*' };
        out.push(format!("{mark}{:>6} term {:<4} {kind}", e.index, e.term));
    }
    if entries.iter().any(|e| e.index > commit) {
        out.push(String::from("* = not yet agreed by a majority"));
    }
    if damaged {
        out.push(String::from("note: the stored log has a damaged tail"));
    }
}

/// Operator verbs that move the outputs.  The caller has checked local
/// console, human origin and an Admin sign-in.
pub fn step_down() -> &'static str {
    let Some(mut guard) = SVC.try_lock() else {
        return "busy, try again";
    };
    let Some(s) = guard.as_mut() else {
        return "not started";
    };
    if s.group.as_ref().is_none_or(|g| g.role() != Role::Leader) {
        return "this device is not the leader";
    }
    let now = super::wallclock::monotonic_ms();
    s.step(now, Input::StepDown, true);
    s.queue_audit("stepdown", AuditResult::Success, 0);
    s.flush_audit();
    "stepped down; another member takes over if a majority agrees"
}

pub fn takeover() -> &'static str {
    let Some(mut guard) = SVC.try_lock() else {
        return "busy, try again";
    };
    let Some(s) = guard.as_mut() else {
        return "not started";
    };
    if s.group.is_none() {
        return "this device is not a member";
    }
    let now = super::wallclock::monotonic_ms();
    s.step(now, Input::ManualTakeover, true);
    while let Some(i) = s.inputs.pop_front() {
        s.step(now, i, true);
    }
    let owns = OWNS.load(Ordering::Acquire);
    s.queue_audit(
        if owns { "takeover" } else { "refused" },
        if owns {
            AuditResult::Success
        } else {
            AuditResult::Denied
        },
        if owns { 0 } else { 4 },
    );
    s.flush_audit();
    if owns {
        "this device now owns the outputs"
    } else {
        "refused: the leader is still heard, or this device is a witness"
    }
}

/// A refusal from the console layer, audited here so every refusal has a row.
pub fn note_refused(reason: u32) {
    audit_log(
        0,
        AuditAction::Redundancy,
        "group/refused",
        AuditResult::Denied,
        reason,
    );
}

/// `group key <64 hex>` (Admin, local console; the caller checked).  The
/// member rejoins with the new key on the next main-loop pass.
pub fn set_key(key: &[u8; 32]) -> Result<(), &'static str> {
    super::group_net::save_key(key).map_err(|_| "could not save the key")?;
    if let Some(mut g) = SVC.try_lock() {
        if let Some(s) = g.as_mut() {
            s.release_now();
            s.group = None;
            if let Some(n) = s.net.take() {
                n.close();
            }
            s.me = None;
            s.no_key = false;
            s.held.clear();
            s.note(String::from("group key changed: rejoining"));
            s.queue_audit("key", AuditResult::Success, 0);
            s.flush_audit();
        }
    }
    Ok(())
}

/// The backend for the declared lines.  No line and no vendor arbiter: none.
fn make_peer_hw(
    decl: &Decl<'static>,
    me: MemberId,
) -> alloc::boxed::Box<dyn super::group_peer_hw::PeerHw> {
    let hw = decl.peer_hw();
    let any =
        hw.fence.is_some() || hw.alive.is_some() || hw.select.is_some() || hw.power_ok.is_some();
    if !any && decl.witness() != WitnessKind::VendorArbiter {
        return alloc::boxed::Box::new(super::group_peer_hw::NoPeerHw);
    }
    #[cfg(feature = "group-peer-qemu")]
    {
        let _ = hw;
        alloc::boxed::Box::new(super::group_peer_hw::EmuPeerHw::new(me))
    }
    #[cfg(all(not(feature = "group-peer-qemu"), feature = "soc-rk3588"))]
    {
        // Lines are wired to ONE other board: only a two-member group has one.
        let peer = if decl.member_count() == 2 {
            (0..2)
                .filter_map(|i| decl.member(i))
                .map(|m| m.id)
                .find(|id| *id != me)
        } else {
            None
        };
        alloc::boxed::Box::new(super::group_peer_hw::GpioPeerHw::new(hw, peer))
    }
    #[cfg(not(any(feature = "group-peer-qemu", feature = "soc-rk3588")))]
    {
        let _ = (hw, me);
        alloc::boxed::Box::new(super::group_peer_hw::NoPeerHw)
    }
}

#[cfg(all(feature = "group-peer-qemu", feature = "soc-rk3588"))]
compile_error!("group-peer-qemu is a QEMU bench transport; never build it for a board");
#[cfg(all(
    feature = "group-peer-qemu",
    any(feature = "safety-link-qemu", feature = "sensor-uart-qemu")
))]
compile_error!(
    "group-peer-qemu uses virt's second PL011, as do safety-link-qemu and sensor-uart-qemu"
);

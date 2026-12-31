//! Bluetooth Low Energy service (2026-12-19, feature `bluetooth`).
//!
//! The glue between the pure host stack (`crates/nxbt`) and the kernel: the
//! transport to the controller, the kernel's AES / P-256 / DRBG, the saved
//! switch and the bond store, and a small blocking API the console verb
//! (`bt_cli.rs`) and the Python module (`bt_ffi.rs`) share.
//!
//! Rules kept here:
//!  * The radio is OFF until a signed profile or an Admin (`bt on`) switches
//!    it on; the switch is saved.  `NEXUSAI_BT_DEFAULT=on` bakes the other default into an
//!    image (`make flash BT=1`).
//!  * Central role and LE Secure Connections only (the stack's own limits).
//!    A new pairing is always the operator's act: a peer that asks for
//!    security without a stored bond gets a console notice, nothing more,
//!    and a bond the peer no longer accepts is reported, never silently
//!    replaced.
//!  * A signed policy (`bt_policy`, 2026-12-29) can let staff pair the
//!    sensors it lists, or narrow all of this.  Connect, pair and `usable`
//!    ask it, below the console and Python alike.
//!  * The bond file holds link keys: `/etc/agentic/bt/bonds.db` is a
//!    kernel-only path (no console, SFTP or Python read), written only from
//!    pump origins where a file write is legal (EFS2 has no lock).  Under
//!    the default per-boot FS key the file does not survive a reboot, so
//!    bonds are then per boot.
//!  * Nothing a peer sends reaches the console unsanitised (`clean`), and
//!    no value read from a peer is audited or logged - rows carry the
//!    address and counts only.
//!
//! Driven by `svc::service_pump` from every origin (a link's supervision
//! and the 30 s protocol timers must keep going through a long inference);
//! one atomic load when the switch is off; `try_lock` only.
//!
//! BOARD-UNVERIFIED in every part.  QEMU runs it against the simulated
//! controller of `nxbt::sim` (feature `bt-sim`), never a radio.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use nxbt::rtl::{self, Loader, Step};
use nxbt::{Addr, Bond, Env, Event, Gatt, Host, Io, IoCap, Pkt, Refused, State, Uuid, MAX_CONN};
use nxmdm::bluetooth::{Code, No, Policy, Sensor};
use spin::Mutex;

use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG, CHAIN_HASH_BYTES};
use crate::kernel::bt_policy::InForce;
#[cfg(feature = "micropython")]
use crate::kernel::script_marks::ResetProblem;
use crate::kernel::svc_policy::PumpOrigin;
use crate::kernel::{bt_policy, crypto, fs, wallclock};

pub const DIR: &str = "/etc/agentic/bt";
pub const BONDS_PATH: &str = "/etc/agentic/bt/bonds.db";
pub const CONF_PATH: &str = "/etc/agentic/bt/bt.conf";
const BAKED_DEFAULT: Option<&str> = option_env!("NEXUSAI_BT_DEFAULT");
const MAX_BONDS: usize = 8;
const MAX_SEEN: usize = 32;
const MAX_NOTES: usize = 64;
const PATCH_CMD_TIMEOUT_MS: u64 = 5_000;

static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The switch as saved.  It differs from `ACTIVE` while a policy that switched
/// the radio off waits for the open app to end.
static SWITCH: AtomicBool = AtomicBool::new(false);
/// A policy came and links or the radio may not fit it yet (`policy_settle`).
static UNSETTLED: AtomicBool = AtomicBool::new(false);
/// One bit per link made before the policy in force: it goes on until
/// `policy_settle`, so that no app loses its sensor in the middle.
static KEPT: AtomicU8 = AtomicU8::new(0);
const _: () = assert!(MAX_CONN <= 8);
static BT: Mutex<Option<Svc>> = Mutex::new(None);

// ── The kernel's primitives for the stack ───────────────────────────────────

struct KCrypto;

impl nxbt::Crypto for KCrypto {
    fn aes128(&mut self, key: &[u8; 16], block: &mut [u8; 16]) {
        use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
        aes::Aes128::new(GenericArray::from_slice(key))
            .encrypt_block(GenericArray::from_mut_slice(block));
    }
    fn random(&mut self, out: &mut [u8]) -> bool {
        // Pairing nonces and keys: only from a healthy, seeded generator.
        crate::kernel::rng::try_getrandom(out).is_ok()
    }
    fn p256_keypair(&mut self, sk: &mut [u8; 32], pk: &mut [u8; 64]) -> bool {
        use p256::elliptic_curve::sec1::ToSec1Point;
        for _ in 0..32 {
            if !self.random(sk) {
                return false;
            }
            if let Ok(s) = p256::SecretKey::from_slice(sk) {
                let e = s.public_key().to_sec1_point(false);
                if e.as_bytes().len() == 65 {
                    pk.copy_from_slice(&e.as_bytes()[1..]);
                    return true;
                }
            }
        }
        false
    }
    fn p256_dh(&mut self, sk: &[u8; 32], peer: &[u8; 64], out: &mut [u8; 32]) -> bool {
        let mut sec1 = [4u8; 65];
        sec1[1..].copy_from_slice(peer);
        // `from_sec1_bytes` refuses a point that is not on the curve.
        let (Ok(p), Ok(s)) = (
            p256::PublicKey::from_sec1_bytes(&sec1),
            p256::SecretKey::from_slice(sk),
        ) else {
            return false;
        };
        let shared = p256::ecdh::diffie_hellman(s.to_nonzero_scalar(), p.as_affine());
        out.copy_from_slice(shared.raw_secret_bytes());
        true
    }
}

// ── Transport ───────────────────────────────────────────────────────────────

enum Link {
    None,
    #[cfg(feature = "bt-sim")]
    Sim(alloc::boxed::Box<nxbt::sim::Sim>),
    #[cfg(feature = "bt-usb")]
    Usb,
}

impl Link {
    fn detect() -> Self {
        #[cfg(feature = "bt-sim")]
        {
            return Link::Sim(alloc::boxed::Box::new(nxbt::sim::Sim::new(sim_cfg())));
        }
        #[cfg(all(feature = "bt-usb", not(feature = "bt-sim")))]
        {
            if crate::drivers::bt_usb::present() {
                return Link::Usb;
            }
        }
        #[allow(unreachable_code)]
        Link::None
    }

    fn name(&self) -> &'static str {
        match self {
            Link::None => "none",
            #[cfg(feature = "bt-sim")]
            Link::Sim(_) => "simulated",
            #[cfg(feature = "bt-usb")]
            Link::Usb => "usb",
        }
    }

    fn alive(&self) -> bool {
        match self {
            Link::None => false,
            #[cfg(feature = "bt-sim")]
            Link::Sim(_) => true,
            #[cfg(feature = "bt-usb")]
            Link::Usb => crate::drivers::bt_usb::present(),
        }
    }

    /// Does this controller need a vendor patch before HCI Reset?
    fn realtek(&self) -> bool {
        match self {
            #[cfg(feature = "bt-usb")]
            Link::Usb => crate::drivers::bt_usb::vendor() == 0x0BDA,
            _ => false,
        }
    }

    fn send(&mut self, kind: Pkt, data: &[u8]) {
        match self {
            Link::None => {}
            #[cfg(feature = "bt-sim")]
            Link::Sim(s) => s.from_host(kind, data, &mut KCrypto),
            #[cfg(feature = "bt-usb")]
            Link::Usb => {
                let _ = crate::drivers::bt_usb::send(kind, data);
            }
        }
    }

    fn recv(&mut self, out: &mut [u8], now: u64) -> Option<(Pkt, usize)> {
        let _ = now;
        match self {
            Link::None => None,
            #[cfg(feature = "bt-sim")]
            Link::Sim(s) => {
                s.tick(now, &mut KCrypto);
                s.pop(out)
            }
            #[cfg(feature = "bt-usb")]
            Link::Usb => crate::drivers::bt_usb::recv(out),
        }
    }
}

/// TEST ONLY: `fault inject bt-sim-io <0..4>`, from the next start on.
#[cfg(all(feature = "bt-sim", feature = "fault-injection"))]
pub static SIM_IO: AtomicU8 = AtomicU8::new(u8::MAX);
/// TEST ONLY: `fault inject bt-sim-slow <ms>`: how long the simulated sensor
/// takes for its first answer, from the next start on.
#[cfg(all(feature = "bt-sim", feature = "fault-injection"))]
pub static SIM_SLOW_MS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// TEST ONLY: `fault inject bt-bonds-full`: every place for a pairing is
/// taken, in RAM and until the radio restarts; nothing is written.
#[cfg(all(feature = "bt-sim", feature = "fault-injection"))]
pub fn fault_fill_bonds() {
    let _ = with(|s| {
        for n in s.sh.bonds.len()..MAX_BONDS {
            s.sh.bonds.push(nxbt::Bond {
                addr: Addr::new(1, [n as u8, 0, 0, 0, 0, 0xC2]),
                ltk: [0; 16],
                irk: [0; 16],
                authenticated: true,
            });
        }
        Ok(())
    });
}

/// The simulated peripheral's pairing capability, chosen at build time so
/// the QEMU scenario can run each method (`NEXUSAI_BT_SIM_IO`, 0..=4).
#[cfg(feature = "bt-sim")]
fn sim_cfg() -> nxbt::sim::Cfg {
    let mut c = nxbt::sim::Cfg::new();
    if let Some(v) = option_env!("NEXUSAI_BT_SIM_IO").and_then(|s| s.trim().parse::<u8>().ok()) {
        c.io = v.min(4);
    }
    #[cfg(feature = "fault-injection")]
    if let v @ 0..=4 = SIM_IO.load(Ordering::Relaxed) {
        c.io = v;
    }
    #[cfg(feature = "fault-injection")]
    {
        c.mtu_delay_ms = SIM_SLOW_MS.load(Ordering::Relaxed);
    }
    c
}

// ── What the stack reports, kept for the callers ────────────────────────────

#[derive(Clone)]
pub struct Seen {
    pub addr: Addr,
    pub rssi: i8,
    pub connectable: bool,
    pub name: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pairing {
    Idle,
    Running,
    /// Both devices must show these six digits.
    Confirm(u32),
    /// Type these six digits on the other device.
    Show(u32),
    /// Type here the six digits the other device shows.
    Ask,
    Done {
        authenticated: bool,
    },
    Failed(u8),
}

#[derive(Clone, Copy)]
pub struct Service {
    pub start: u16,
    pub end: u16,
    pub uuid: Uuid,
}
#[derive(Clone, Copy)]
pub struct Characteristic {
    pub decl: u16,
    pub value: u16,
    pub props: u8,
    pub uuid: Uuid,
}

#[derive(Default)]
struct GattRes {
    services: Vec<Service>,
    chars: Vec<Characteristic>,
    descs: Vec<(u16, Uuid)>,
    value: Vec<u8>,
    /// `Some(Ok)` / `Some(Err(att code))` once the running procedure ended.
    done: Option<Result<(), u8>>,
}

/// Links scripts made, for the interpreter reset (2026-12-24).  Kept here
/// and not in `bt_ffi`, because only the stack's own events see a link end
/// by the peer or by the operator before its number is given out again.
static SCRIPT_LINKS: crate::kernel::script_marks::LinkMarks =
    crate::kernel::script_marks::LinkMarks::new();

fn sensor(a: &Addr) -> Sensor {
    Sensor {
        random: a.kind == 1,
        address: a.display(),
    }
}

/// Does the policy let us use a link to `addr` with these properties?
fn fits(policy: &Policy, addr: &Addr, encrypted: bool, authenticated: bool) -> bool {
    policy.may_connect(sensor(addr)).is_ok() && policy.may_use(encrypted, authenticated).is_ok()
}

/// Made before the policy in force, and usable until then.
/// Links the agent opened (a bit per connection; owner decision 2026-12-30,
/// security review the same day).  The agent reads, writes, takes
/// notifications from and closes only these: a link a person or an app
/// opened - a paired sensor in use - does not exist for it.
static AGENT_LINKS: AtomicU8 = AtomicU8::new(0);

fn agent_link_clear(conn: u8) {
    if (conn as usize) < MAX_CONN {
        AGENT_LINKS.fetch_and(!(1 << conn), Ordering::AcqRel);
    }
}

/// For agent origin: is this one of its own links?  Anybody else: yes.
fn agent_may_use(conn: u8) -> bool {
    !crate::kernel::python::script_origin_is_agent()
        || ((conn as usize) < MAX_CONN && AGENT_LINKS.load(Ordering::Acquire) & (1 << conn) != 0)
}

fn is_kept(conn: u8) -> bool {
    KEPT.load(Ordering::Acquire) & (1 << conn) != 0
}

/// May this link be used as it is now?  The one rule for what is received and
/// for what a new policy keeps; `usable` adds the reason and the wait.
fn allowed(conn: u8, addr: Option<Addr>, encrypted: bool, authenticated: bool) -> bool {
    is_kept(conn)
        || switched_on()
            && bt_policy::ask(|p| match (p, addr) {
                (InForce::None, _) => true,
                (InForce::Policy(s), Some(addr)) => {
                    fits(&s.policy, &addr, encrypted, authenticated)
                }
                _ => false,
            })
}

struct Shared {
    seen: Vec<Seen>,
    bonds: Vec<Bond>,
    bonds_dirty: bool,
    /// A link to close at the next pump (a pairing that was not accepted).
    drop_conn: Option<u8>,
    conn_result: Option<Result<u8, u8>>,
    pair: [Pairing; MAX_CONN],
    gatt: [GattRes; MAX_CONN],
    /// The device at the other end, and whether a code proved it is that one.
    peer: [Option<Addr>; MAX_CONN],
    proven: [bool; MAX_CONN],
    /// An Admin started the pairing: it may push an older one out.
    may_evict: [bool; MAX_CONN],
    /// The agent said yes to the digits of this pairing: nobody compared
    /// them, so it is saved as paired without a code (2026-12-30).
    agent_yes: [bool; MAX_CONN],
    /// The key this link runs on came from such a pairing.  Apart from
    /// `agent_yes`, which a later pairing ATTEMPT resets: a failed attempt
    /// must not make the old key proven (2026-12-30, review).
    key_by_agent: [bool; MAX_CONN],
    /// Who started the pairing, for the row written when it ends.
    pair_user: [u32; MAX_CONN],
    /// One was pushed out: owed to the audit log (`audit_pair`).
    evicted: bool,
    notes: VecDeque<(u8, u16, Vec<u8>)>,
    notes_dropped: u32,
    notices: VecDeque<String>,
    failed: Option<(u16, u8)>,
}

impl Shared {
    fn saved(&self, addr: &Addr) -> Option<&Bond> {
        self.bonds
            .iter()
            .find(|b| b.addr == *addr || nxbt::crypto::irk_matches(&mut KCrypto, &b.irk, addr))
    }

    /// May what this device sends be kept?
    fn may_note(&self, conn: u8) -> bool {
        let i = conn as usize;
        // Proven means encrypted, too.
        allowed(conn, self.peer[i], self.proven[i], self.proven[i])
    }

    /// What one connection left here.
    fn forget_conn(&mut self, conn: u8) {
        self.notes.retain(|n| n.0 != conn);
        if let Some(g) = self.gatt.get_mut(conn as usize) {
            *g = GattRes::default();
        }
        if let Some(p) = self.pair.get_mut(conn as usize) {
            *p = Pairing::Idle;
        }
    }

    /// The host stopped and forgot every link without reporting one ended
    /// (unplugged, failed, started again).  Whoever waits gets an answer.
    fn links_gone(&mut self) {
        for i in 0..MAX_CONN {
            let pairing = matches!(
                self.pair[i],
                Pairing::Running | Pairing::Confirm(_) | Pairing::Show(_) | Pairing::Ask
            );
            self.forget_conn(i as u8);
            self.gatt[i].done = Some(Err(nxbt::att::err::TIMEOUT));
            if pairing {
                self.pair[i] = Pairing::Failed(nxbt::smp_reason::UNSPECIFIED);
            }
        }
        self.drop_conn = None;
        // 0x16 = ended by the local side.
        self.conn_result = Some(Err(0x16));
        SCRIPT_LINKS.all_gone();
    }
}

struct Ctx<'a> {
    link: &'a mut Link,
    sh: &'a mut Shared,
}

/// Text from a peer, made safe for a console line: printable ASCII only,
/// at most 24 characters.
fn clean(b: &[u8]) -> String {
    b.iter()
        .take(24)
        .map(|&c| {
            if (0x20..0x7F).contains(&c) {
                c as char
            } else {
                '?'
            }
        })
        .collect()
}

pub fn addr_text(a: &Addr) -> String {
    let d = a.display();
    alloc::format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}{}",
        d[0],
        d[1],
        d[2],
        d[3],
        d[4],
        d[5],
        if a.kind == 1 { " (random)" } else { "" }
    )
}

impl Shared {
    fn note(&mut self, s: String) {
        if self.notices.len() < 8 {
            self.notices.push_back(s);
        }
    }
}

impl Io for Ctx<'_> {
    fn send(&mut self, kind: Pkt, data: &[u8]) {
        self.link.send(kind, data);
    }

    fn bond(&mut self, addr: &Addr) -> Option<Bond> {
        self.sh.saved(addr).copied().filter(|b| {
            // Kept in the file, and not used while the policy says no.
            bt_policy::ask(|p| match p {
                InForce::None => true,
                InForce::Damaged => false,
                InForce::Policy(s) => fits(&s.policy, &b.addr, true, b.authenticated),
            })
        })
    }

    fn event(&mut self, ev: Event<'_>) {
        let sh = &mut *self.sh;
        match ev {
            Event::Ready { .. } => {}
            Event::Failed { opcode, status } => {
                sh.failed = Some((opcode, status));
                sh.links_gone(); // the host stopped itself
                sh.note(alloc::format!(
                    "bt: the controller stopped answering (command 0x{opcode:04x}, status 0x{status:02x}); `bt off` then `bt on` restarts it"
                ));
            }
            Event::Adv { addr, rssi, connectable, data } => {
                let name = nxbt::att::adv_name(data).map(clean);
                if let Some(s) = sh.seen.iter_mut().find(|s| s.addr == addr) {
                    s.rssi = rssi;
                    s.connectable |= connectable;
                    if let Some(n) = name {
                        s.name = n;
                    }
                } else if sh.seen.len() < MAX_SEEN {
                    sh.seen.push(Seen { addr, rssi, connectable, name: name.unwrap_or_default() });
                }
            }
            Event::Connected { conn, addr } => {
                SCRIPT_LINKS.began(conn);
                sh.conn_result = Some(Ok(conn));
                sh.pair[conn as usize] = Pairing::Idle;
                sh.agent_yes[conn as usize] = false;
                sh.key_by_agent[conn as usize] = false;
                sh.gatt[conn as usize] = GattRes::default();
                sh.peer[conn as usize] = Some(addr);
                sh.proven[conn as usize] = false;
                KEPT.fetch_and(!(1 << conn), Ordering::AcqRel);
                crate::kernel::interaction_svc::bt_link(&addr_text(&addr), "connect");
            }
            Event::ConnectFailed { status } => {
                SCRIPT_LINKS.attempt_over();
                sh.conn_result = Some(Err(status));
            }
            Event::Disconnected { conn, reason } => {
                SCRIPT_LINKS.ended(conn);
                agent_link_clear(conn);
                let i = conn as usize;
                if sh.gatt[i].done.is_none() {
                    sh.gatt[i].done = Some(Err(nxbt::att::err::TIMEOUT));
                }
                if matches!(sh.pair[i], Pairing::Running | Pairing::Confirm(_) | Pairing::Show(_) | Pairing::Ask) {
                    sh.pair[i] = Pairing::Failed(nxbt::smp_reason::UNSPECIFIED);
                }
                sh.notes.retain(|n| n.0 != conn);
                crate::kernel::interaction_svc::bt_link("-", "disconnect");
                sh.note(alloc::format!("bt: connection {conn} ended (reason 0x{reason:02x})"));
            }
            Event::PairingConfirm { conn, digits } => sh.pair[conn as usize] = Pairing::Confirm(digits),
            Event::PasskeyShow { conn, digits } => sh.pair[conn as usize] = Pairing::Show(digits),
            Event::PasskeyAsk { conn } => sh.pair[conn as usize] = Pairing::Ask,
            Event::Paired { conn, bond } => {
                // Another policy may have come while the digits were compared
                // (2026-12-29, security review).
                let i = conn as usize;
                // Digits only the agent "compared" prove nothing.
                let mut bond = bond;
                // A new key took effect, whatever happens to the bond below.
                sh.key_by_agent[i] = sh.agent_yes[i];
                if sh.agent_yes[i] {
                    sh.proven[i] = false;
                    bond.authenticated = false;
                }
                let who = sh.pair_user[i];
                let allowed = sh.peer[i].is_some_and(|addr| match policy_pairs(&addr, who) {
                    Ok(Code::Required) => bond.authenticated,
                    Ok(Code::Optional) => true,
                    Err(_) => false,
                });
                if !allowed {
                    sh.pair[i] = Pairing::Failed(nxbt::smp_reason::NOT_ALLOWED);
                    // A link an open app uses is not cut, only not saved.
                    if !is_kept(conn) {
                        sh.drop_conn = Some(conn);
                    }
                    return;
                }
                // A pairing is already saved under this identity.  The
                // identity is the peer's claim, so a second device must
                // not be able to take the first one's place: the saved
                // pairing stays, the new key is dropped with the link, and
                // the operator decides with `bt forget` (2026-12-19,
                // security review).
                if sh.bonds.iter().any(|b| b.addr == bond.addr) {
                    sh.pair[conn as usize] = Pairing::Failed(nxbt::smp_reason::ALREADY_BONDED);
                    sh.drop_conn = Some(conn);
                    return;
                }
                if sh.bonds.len() == MAX_BONDS && !sh.may_evict[conn as usize] {
                    // Free when it started, taken since by another pairing.
                    sh.pair[conn as usize] = Pairing::Failed(nxbt::smp_reason::NO_ROOM);
                    sh.drop_conn = Some(conn);
                    return;
                }
                if sh.bonds.len() == MAX_BONDS {
                    // Never a listed one for a new one: the list fits.
                    let policy = bt_policy::policy();
                    let lists = |b: &Bond| policy.as_ref().is_some_and(|p| p.lists(sensor(&b.addr)));
                    let at = sh.bonds.iter().position(|b| !lists(b)).unwrap_or(0);
                    sh.bonds.remove(at);
                    sh.evicted = true;
                    sh.note(String::from("bt: no room left: the oldest saved pairing was removed for the new one"));
                }
                sh.bonds.push(bond);
                sh.bonds_dirty = true;
                sh.pair[conn as usize] = Pairing::Done { authenticated: bond.authenticated };
            }
            Event::PairingFailed { conn, reason } => sh.pair[conn as usize] = Pairing::Failed(reason),
            Event::Encrypted { conn, authenticated } => {
                sh.proven[conn as usize] = authenticated && !sh.key_by_agent[conn as usize];
            }
            Event::EncryptionLost { conn } => {
                sh.proven[conn as usize] = false;
                // It is not the link any more that was in use.
                KEPT.fetch_and(!(1 << conn), Ordering::AcqRel);
                sh.note(alloc::format!("bt: connection {conn}: the link is no longer encrypted"));
            }
            Event::BondRefused { conn, status } => sh.note(alloc::format!(
                "bt: connection {conn}: the device no longer accepts the saved pairing (0x{status:02x}). If it was reset, `bt forget` it and pair again; if not, something else is answering in its name."
            )),
            Event::SecurityRequest { conn } => sh.note(alloc::format!(
                "bt: connection {conn}: the device asks to be paired; `bt pair {conn}` if you want that"
            )),
            Event::Gatt { conn, ev } => {
                let g = &mut sh.gatt[conn as usize];
                match ev {
                    Gatt::Mtu(_) => {}
                    Gatt::Service { start, end, uuid } => {
                        if g.services.len() < 64 {
                            g.services.push(Service { start, end, uuid });
                        }
                    }
                    Gatt::Characteristic { decl, value, props, uuid } => {
                        if g.chars.len() < 128 {
                            g.chars.push(Characteristic { decl, value, props, uuid });
                        }
                    }
                    Gatt::Descriptor { handle, uuid } => {
                        if g.descs.len() < 128 {
                            g.descs.push((handle, uuid));
                        }
                    }
                    Gatt::Value { data, .. } => {
                        if g.value.len() + data.len() <= nxbt::ATT_VALUE_MAX {
                            g.value.extend_from_slice(data);
                        }
                    }
                    Gatt::Written { .. } => {}
                    Gatt::Notification { handle, data } | Gatt::Indication { handle, data } => {
                        if !sh.may_note(conn) {
                            return;
                        }
                        if sh.notes.len() == MAX_NOTES {
                            sh.notes.pop_front();
                            sh.notes_dropped = sh.notes_dropped.wrapping_add(1);
                        }
                        sh.notes.push_back((conn, handle, data.to_vec()));
                    }
                    Gatt::Done => g.done = Some(Ok(())),
                    Gatt::Error { code, .. } => g.done = Some(Err(code)),
                }
            }
        }
    }
}

// ── The service ─────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Off,
    NoController,
    /// No vendor patch in this image for a controller that needs one.
    NoPatch,
    Patching,
    PatchFailed,
    Starting,
    Up,
    Failed,
}

struct Svc {
    host: Host,
    link: Link,
    sh: Shared,
    phase: Phase,
    loader: Option<Loader<'static>>,
    patch_deadline: u64,
    patch_resume: u64,
    patch_error: Option<rtl::RtlError>,
    last_probe: u64,
}

fn now_ms() -> u64 {
    wallclock::monotonic_ms()
}

fn firmware() -> Option<&'static [u8]> {
    #[cfg(feature = "bt-usb")]
    {
        return crate::drivers::rtl_bt_blob::firmware();
    }
    #[allow(unreachable_code)]
    None
}

impl Svc {
    fn new() -> Self {
        Self {
            // The console can show digits and take an answer.
            host: Host::new(IoCap::KeyboardDisplay),
            link: Link::None,
            sh: Shared {
                seen: Vec::new(),
                bonds: Vec::new(),
                bonds_dirty: false,
                drop_conn: None,
                conn_result: None,
                pair: [Pairing::Idle; MAX_CONN],
                gatt: core::array::from_fn(|_| GattRes::default()),
                peer: [None; MAX_CONN],
                proven: [false; MAX_CONN],
                may_evict: [false; MAX_CONN],
                agent_yes: [false; MAX_CONN],
                key_by_agent: [false; MAX_CONN],
                pair_user: [BY_POLICY; MAX_CONN],
                evicted: false,
                notes: VecDeque::new(),
                notes_dropped: 0,
                notices: VecDeque::new(),
                failed: None,
            },
            phase: Phase::Off,
            loader: None,
            patch_deadline: 0,
            patch_resume: 0,
            patch_error: None,
            last_probe: 0,
        }
    }

    fn env_host<R>(&mut self, f: impl FnOnce(&mut Host, &mut Env) -> R) -> R {
        let mut ctx = Ctx {
            link: &mut self.link,
            sh: &mut self.sh,
        };
        let mut env = Env {
            io: &mut ctx,
            crypto: &mut KCrypto,
            now_ms: now_ms(),
        };
        f(&mut self.host, &mut env)
    }

    /// Look for a controller and begin its bring-up.
    fn bring_up(&mut self) {
        self.host.stop();
        self.sh.links_gone();
        self.sh.failed = None;
        self.sh.seen.clear();
        self.link = Link::detect();
        if matches!(self.link, Link::None) {
            self.phase = Phase::NoController;
            return;
        }
        if self.link.realtek() {
            let Some(fw) = firmware() else {
                self.phase = Phase::NoPatch;
                return;
            };
            let mut l = Loader::new(fw);
            let mut buf: rtl::CmdBuf = [0; 256];
            let step = l.start(&mut buf);
            self.loader = Some(l);
            self.phase = Phase::Patching;
            self.patch_step(step, &buf);
            return;
        }
        self.phase = Phase::Starting;
        self.env_host(|h, e| h.start(e));
    }

    fn patch_step(&mut self, step: Step, buf: &rtl::CmdBuf) {
        match step {
            Step::Send(n) => {
                self.link.send(Pkt::Cmd, &buf[..n]);
                self.patch_deadline = now_ms() + PATCH_CMD_TIMEOUT_MS;
                self.patch_resume = 0;
            }
            Step::SendThenWait(n) => {
                self.link.send(Pkt::Cmd, &buf[..n]);
                self.patch_resume = now_ms() + 200;
                self.patch_deadline = self.patch_resume + PATCH_CMD_TIMEOUT_MS;
            }
            Step::Done => {
                if let Some(l) = &self.loader {
                    // A status line, not a question to the operator: log
                    // only unless `console notices on` (owner, 2026-12-31:
                    // it landed on the prompt after the first answer).
                    crate::kernel::console_log::status_note(&alloc::format!(
                        "bt: controller patched (ROM version {}, key id {} read {:?}, now running {:04x}/{:04x})",
                        l.rom_version, l.key_id, l.key_read, l.running.0, l.running.1
                    ));
                }
                self.loader = None;
                self.phase = Phase::Starting;
                self.env_host(|h, e| h.start(e));
            }
            Step::Failed(e) => {
                self.loader = None;
                self.patch_error = Some(e);
                self.phase = Phase::PatchFailed;
                self.sh
                    .note(alloc::format!("bt: the controller patch failed: {e:?}"));
            }
        }
    }

    fn pump(&mut self) {
        let now = now_ms();
        match self.phase {
            Phase::Off => return,
            Phase::NoController | Phase::NoPatch => {
                // A controller may still be enumerating; look once a second.
                if now >= self.last_probe + 1000 {
                    self.last_probe = now;
                    self.bring_up();
                }
                return;
            }
            _ => {}
        }
        if !self.link.alive() {
            // Unplugged: every connection and pairing in progress is gone.
            self.host.stop();
            self.sh.links_gone();
            self.loader = None;
            self.link = Link::None;
            self.phase = Phase::NoController;
            self.sh.note(String::from("bt: the controller went away"));
            return;
        }
        let mut buf = [0u8; nxbt::usb::ASM_MAX];
        for _ in 0..32 {
            let Some((kind, n)) = self.link.recv(&mut buf, now) else {
                break;
            };
            if self.phase == Phase::Patching {
                if let (Pkt::Evt, Some(nxbt::hci::Evt::CmdComplete { opcode, ret })) =
                    (kind, nxbt::hci::parse_event(&buf[..n]))
                {
                    let mut out: rtl::CmdBuf = [0; 256];
                    let step = match self.loader.as_mut() {
                        Some(l) => l.on_complete(opcode, ret, &mut out),
                        None => Step::Failed(rtl::RtlError::UnknownChip),
                    };
                    self.patch_step(step, &out);
                }
                continue;
            }
            self.env_host(|h, e| h.on_packet(kind, &buf[..n], e));
        }
        if self.phase == Phase::Patching {
            if self.patch_resume != 0 && now >= self.patch_resume {
                let mut out: rtl::CmdBuf = [0; 256];
                let step = self.loader.as_mut().map(|l| l.resume(&mut out));
                if let Some(step) = step {
                    self.patch_step(step, &out);
                }
            } else if now >= self.patch_deadline {
                self.patch_step(Step::Failed(rtl::RtlError::Refused(0, 0xFF)), &[0; 256]);
            }
            return;
        }
        self.env_host(|h, e| h.tick(e));
        self.phase = match self.host.state() {
            State::Ready => Phase::Up,
            State::Starting => Phase::Starting,
            State::Failed => Phase::Failed,
            State::Off => self.phase,
        };
    }

    fn save_bonds(&mut self) -> bool {
        let mut buf = alloc::vec![0u8; 32 + MAX_BONDS * nxbt::store::LINE_MAX];
        let Some(n) = nxbt::store::serialize(&self.sh.bonds, &mut buf) else {
            return false;
        };
        ensure_dir();
        let ok = fs::upsert_file_path(BONDS_PATH, &buf[..n]).is_ok();
        // Link keys were in this buffer.
        buf.iter_mut().for_each(|b| *b = 0);
        if ok {
            self.sh.bonds_dirty = false;
        }
        ok
    }

    fn load_bonds(&mut self) {
        let mut buf = alloc::vec![0u8; 32 + MAX_BONDS * nxbt::store::LINE_MAX];
        self.sh.bonds.clear();
        if let Ok(n) = fs::read_file_path(BONDS_PATH, &mut buf) {
            let mut got = Vec::new();
            let whole = core::str::from_utf8(&buf[..n])
                .ok()
                .and_then(|t| nxbt::store::parse(t, |b| got.push(b)));
            match whole {
                Some(_) => {
                    got.truncate(MAX_BONDS);
                    self.sh.bonds = got;
                }
                // A damaged key file is not half-trusted.
                None => self.sh.note(String::from(
                    "bt: the saved pairings could not be read and are not used; pair again",
                )),
            }
        }
        buf.iter_mut().for_each(|b| *b = 0);
    }
}

pub(super) fn ensure_dir() {
    for d in ["/etc/agentic", DIR] {
        if let Ok(None) = fs::resolve_path(d) {
            let _ = fs::create_dir_path(d);
        }
    }
}

fn audit(user_id: u32, resource: &'static str, result: AuditResult, what: &str) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id,
        action: AuditAction::ConfigChange,
        resource,
        result,
        data_hash: crypto::crc32(what.as_bytes()),
        prev_entry_hash: [0u8; CHAIN_HASH_BYTES],
    });
    // The hash chain keeps a digest; `log show event` carries the readable
    // label.  `what` is a fixed word and a connection number, never an
    // address, a name or a value from a device.
    let outcome = match result {
        AuditResult::Success => crate::kernel::logging::LogOutcome::Success,
        AuditResult::Failure => crate::kernel::logging::LogOutcome::Failure,
        AuditResult::Denied => crate::kernel::logging::LogOutcome::Denied,
    };
    crate::kernel::logging::log_security(
        u64::from(crate::kernel::audit::current_tick()),
        "bluetooth",
        "config-change",
        resource,
        outcome,
        what,
    );
}

/// The row of an act by `who`: one row, with its real result.  An app is no
/// user: its row carries "nobody signed in" and the word.
fn audit_by(who: u32, resource: &'static str, ok: bool, what: &str, tail: &str) {
    let (user_id, by) = match who {
        BY_POLICY => (BY_POLICY, " by policy"),
        BY_APP => (BY_POLICY, " by app"),
        id => (id, ""),
    };
    let result = if ok {
        AuditResult::Success
    } else {
        AuditResult::Failure
    };
    audit(
        user_id,
        resource,
        result,
        &alloc::format!("{what}{by}{tail}"),
    );
}

/// A refusal that is worth a row (agent origin, missing sign-in).
pub fn audit_denied(resource: &'static str, what: &str) {
    audit(u32::MAX, resource, AuditResult::Denied, what);
}

// ── Errors ──────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BtError {
    /// Switched off (`bt on`).
    Off,
    /// Not up: no controller, still starting, or failed.
    NotUp(Phase),
    Busy,
    Timeout,
    NoSuchConn,
    Stack(Refused),
    /// Connection attempt refused by the controller (HCI status).
    Hci(u8),
    /// ATT error code (`nxbt::att::err`).
    Att(u8),
    BadArgument,
    /// The signed policy says no.
    Policy(No),
    PolicyDamaged,
    /// Saved, but from a pairing without a code, which the policy wants.
    PairedWithoutCode,
    /// Every place for a pairing is taken, and only an Admin frees one.
    NoRoom,
}

impl BtError {
    /// A fixed word for the audit row of a refusal by the policy.
    pub fn policy_word(&self) -> Option<&'static str> {
        Some(match self {
            BtError::Policy(No::NotListed) => "not-listed",
            BtError::Policy(No::NeedsCode) => "needs-code",
            BtError::Policy(No::NeedsAdmin) => "needs-admin",
            BtError::Policy(No::AdminOffOnly) => "admin-off-only",
            BtError::PolicyDamaged => "policy-damaged",
            BtError::PairedWithoutCode => "paired-without-code",
            BtError::NoRoom => "no-room",
            _ => return None,
        })
    }

    pub fn text(&self) -> String {
        use nxbt::att::err;
        match self {
            BtError::Off => "Bluetooth is switched off (a signed profile or an Admin switches it on)".into(),
            BtError::NotUp(Phase::NoController) => "no Bluetooth controller found".into(),
            BtError::NotUp(Phase::NoPatch) => {
                "this image carries no patch for the controller (build with the staged firmware)"
                    .into()
            }
            BtError::NotUp(p) => alloc::format!("the controller is not up ({p:?})"),
            BtError::Busy => "busy with another request".into(),
            BtError::Timeout => "no answer in time".into(),
            BtError::NoSuchConn => "no such connection (`bt status`)".into(),
            BtError::Stack(r) => alloc::format!("not possible now ({r:?})"),
            BtError::Hci(s) => alloc::format!("the controller refused (0x{s:02x})"),
            BtError::Att(err::INSUFFICIENT_AUTHENTICATION | err::INSUFFICIENT_ENCRYPTION) => {
                "the device wants a paired, encrypted link first (`bt pair`)".into()
            }
            BtError::Att(err::TIMEOUT) => {
                "the device did not answer and the link was dropped".into()
            }
            BtError::Att(c) => alloc::format!("the device refused (ATT error 0x{c:02x})"),
            BtError::BadArgument => "bad argument".into(),
            BtError::Policy(No::NotListed) => {
                "refused by policy: this sensor is not listed".into()
            }
            BtError::Policy(No::NeedsCode) => {
                "refused by policy: this level needs a six-digit code".into()
            }
            BtError::Policy(No::NeedsAdmin) => {
                "refused by policy: an Admin has to pair this sensor (--by <admin> <password> <code>)".into()
            }
            BtError::Policy(No::AdminOffOnly) => {
                "refused by policy: at level high only a profile switches Bluetooth on".into()
            }
            BtError::NoRoom => {
                "refused: no room for another pairing; an Admin has to `bt forget` one".into()
            }
            BtError::PolicyDamaged => "refused: the signed Bluetooth policy cannot be read".into(),
            BtError::PairedWithoutCode => {
                "this sensor was paired without a code; an Admin can `bt forget` it, then pair again".into()
            }
        }
    }
}

fn with<R>(f: impl FnOnce(&mut Svc) -> Result<R, BtError>) -> Result<R, BtError> {
    let mut g = BT.try_lock().ok_or(BtError::Busy)?;
    let s = g.as_mut().ok_or(BtError::Off)?;
    f(s)
}

fn up<R>(f: impl FnOnce(&mut Svc) -> Result<R, BtError>) -> Result<R, BtError> {
    with(|s| match s.phase {
        Phase::Up => f(s),
        Phase::Off => Err(BtError::Off),
        p => Err(BtError::NotUp(p)),
    })
}

/// Wait (the pump keeps running) until `check` gives an answer.  Switched off
/// meanwhile = `Off` at once: nobody is left who could answer (2026-12-24).
fn wait<R>(timeout_ms: u64, mut check: impl FnMut(&mut Svc) -> Option<R>) -> Result<R, BtError> {
    let mut out = None;
    crate::kernel::svc::wait_until(timeout_ms, || {
        if let Some(mut g) = BT.try_lock() {
            out = match g.as_mut() {
                Some(s) => check(s).map(Ok),
                None => Some(Err(BtError::Off)),
            };
        }
        out.is_some()
    });
    out.unwrap_or(Err(BtError::Timeout))
}

// ── Switch ──────────────────────────────────────────────────────────────────

pub(super) fn saved_switch() -> Option<bool> {
    let mut buf = [0u8; 48];
    let n = fs::read_file_path(CONF_PATH, &mut buf).ok()?;
    match core::str::from_utf8(&buf[..n]).ok()? {
        "nxbt-conf 1\non\nend\n" => Some(true),
        "nxbt-conf 1\noff\nend\n" => Some(false),
        _ => None,
    }
}

pub(super) fn save_switch(on: bool) -> Result<(), ()> {
    ensure_dir();
    let text: &[u8] = if on {
        b"nxbt-conf 1\non\nend\n"
    } else {
        b"nxbt-conf 1\noff\nend\n"
    };
    fs::upsert_file_path(CONF_PATH, text)
        .map(|_| ())
        .map_err(|_| ())
}

/// At boot: the saved switch, else the policy's, else the image default (off
/// unless baked on).  Off while the policy cannot be read.
pub(super) fn load_switch() {
    let on = !bt_policy::damaged()
        && saved_switch().unwrap_or_else(|| match bt_policy::policy() {
            Some(p) => p.on,
            None => BAKED_DEFAULT.map(str::trim) == Some("on"),
        });
    SWITCH.store(on, Ordering::Release);
}

/// What the switch says; the radio may still run for an open app.
pub fn switched_on() -> bool {
    SWITCH.load(Ordering::Acquire)
}

fn start_locked(g: &mut Option<Svc>) {
    let mut s = Svc::new();
    s.load_bonds();
    s.bring_up();
    *g = Some(s);
    ACTIVE.store(true, Ordering::Release);
}

fn stop_locked(g: &mut Option<Svc>) {
    ACTIVE.store(false, Ordering::Release);
    if let Some(s) = g.as_mut() {
        // Tell the controller to stop before the state (and any pairing
        // secret in progress) is dropped.
        let reset = nxbt::hci::cmd(nxbt::hci::opcode::RESET, &[]);
        s.link.send(Pkt::Cmd, &reset.0[..reset.1]);
        s.host.stop();
        s.sh.links_gone();
    }
    *g = None;
}

/// At boot, after `bt_policy::boot_load`: do what the switch says.
pub fn boot_init() -> Option<&'static str> {
    if bt_policy::damaged() {
        return Some("bt: off: the signed policy cannot be read; run mdm apply, or send a profile with bluetooth lines");
    }
    if !switched_on() {
        return None;
    }
    start_locked(&mut BT.lock());
    Some("bt: on (saved)")
}

/// Before another policy counts: remember the links that are in use.  Those the
/// policy until now refuses are not (2026-12-29, review): a new profile must not
/// open them.
pub(super) fn keep_links_in_use() {
    // Not reachable now: keep none, the new policy decides on all of them.
    let mut kept = 0;
    if let Some(g) = BT.try_lock() {
        if let Some(s) = g.as_ref() {
            for conn in 0..MAX_CONN as u8 {
                let Some(c) = s.host.conn(conn) else {
                    continue;
                };
                let proven = c.authenticated && !s.sh.key_by_agent[conn as usize];
                if allowed(conn, Some(c.addr), c.encrypted, proven) {
                    kept |= 1 << conn;
                }
            }
        }
    }
    KEPT.store(kept, Ordering::Release);
}

/// Another policy is in force, with the radio `on` or off.  It counts at once
/// for new links; what is open stays until `policy_settle`.
pub(super) fn policy_changed(on: bool) {
    SWITCH.store(on, Ordering::Release);
    UNSETTLED.store(true, Ordering::Release);
    // Switching on takes nothing from anybody.
    if on && !enabled() {
        if let Some(mut g) = BT.try_lock() {
            start_locked(&mut g);
        }
    }
}

/// Close what the policy in force does not allow, and switch the radio as it
/// says.  From the idle prompt, with no app open: never in the middle of one.
pub fn policy_settle() {
    if !UNSETTLED.load(Ordering::Acquire) {
        return;
    }
    let Some(mut g) = BT.try_lock() else {
        return;
    };
    KEPT.store(0, Ordering::Release);
    UNSETTLED.store(false, Ordering::Release);
    if !switched_on() {
        stop_locked(&mut g);
        drop(g);
        // It said "on" as long as the app kept the radio running.
        crate::kernel::mdm_svc::write_report();
        return;
    }
    let Some(s) = g.as_mut() else {
        return start_locked(&mut g);
    };
    // Sent before, by a link that is worth nothing now.
    let sh = &mut s.sh;
    let mut notes = core::mem::take(&mut sh.notes);
    notes.retain(|n| sh.may_note(n.0));
    sh.notes = notes;
    for conn in 0..MAX_CONN as u8 {
        let refused = s
            .host
            .conn(conn)
            .is_some_and(|c| may_connect(&c.addr).is_err());
        if refused {
            s.sh.note(alloc::format!(
                "bt: connection {conn} closed: the signed policy does not list this sensor"
            ));
            let _ = s.env_host(|h, e| h.disconnect(conn, e));
        }
    }
}

/// `bt on`: asked before the sign-in is read.
pub fn may_switch_on() -> Result<(), BtError> {
    bt_policy::ask(|p| match p {
        InForce::None => Ok(()),
        InForce::Damaged => Err(BtError::PolicyDamaged),
        InForce::Policy(s) => s.policy.may_switch_on().map_err(BtError::Policy),
    })
}

/// The Admin's switch.  `user_id` is the signed-in Admin, or `BY_APP`.
pub fn set_enabled(on: bool, user_id: u32) -> bool {
    let saved = save_switch(on).is_ok();
    SWITCH.store(on, Ordering::Release);
    let mut g = BT.lock();
    if on {
        if g.is_none() {
            start_locked(&mut g);
        }
    } else {
        stop_locked(&mut g);
    }
    drop(g);
    audit_by(
        user_id,
        "bluetooth/switch",
        saved,
        if on { "on" } else { "off" },
        "",
    );
    if bt_policy::in_report().is_some() {
        crate::kernel::mdm_svc::write_report();
    }
    saved
}

pub fn enabled() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// From `svc::service_pump`.
pub fn pump(origin: PumpOrigin) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let Some(mut g) = BT.try_lock() else {
        return;
    };
    let Some(s) = g.as_mut() else {
        return;
    };
    s.pump();
    if let Some(c) = s.sh.drop_conn.take() {
        let _ = s.env_host(|h, e| h.disconnect(c, e));
    }
    let fs_legal = matches!(
        origin,
        PumpOrigin::MainLoop | PumpOrigin::GuiEventLoop | PumpOrigin::PythonVmHook
    );
    if s.sh.bonds_dirty && fs_legal {
        s.save_bonds();
    }
}

/// The next console notice, once.  Called from the main loop.
pub fn take_notice() -> Option<String> {
    BT.try_lock()?.as_mut()?.sh.notices.pop_front()
}

// ── Reading state ───────────────────────────────────────────────────────────

pub struct Status {
    pub phase: Phase,
    pub transport: &'static str,
    pub addr: Addr,
    pub scanning: bool,
    pub conns: Vec<(u8, nxbt::ConnInfo, Pairing)>,
    pub bonds: usize,
    pub bonds_saved: bool,
    pub notes_waiting: usize,
    pub notes_dropped: u32,
    pub patch: Option<(usize, usize)>,
    pub patch_error: Option<rtl::RtlError>,
    pub failed: Option<(u16, u8)>,
}

pub fn status() -> Option<Status> {
    let g = BT.try_lock()?;
    let s = g.as_ref()?;
    Some(Status {
        phase: s.phase,
        transport: s.link.name(),
        addr: s.host.addr(),
        scanning: s.host.scanning(),
        conns: (0..MAX_CONN as u8)
            .filter_map(|i| s.host.conn(i).map(|c| (i, c, s.sh.pair[i as usize])))
            .collect(),
        bonds: s.sh.bonds.len(),
        bonds_saved: !s.sh.bonds_dirty,
        notes_waiting: s.sh.notes.len(),
        notes_dropped: s.sh.notes_dropped,
        patch: s.loader.as_ref().map(Loader::progress),
        patch_error: s.patch_error,
        failed: s.sh.failed,
    })
}

pub fn seen() -> Vec<Seen> {
    BT.try_lock()
        .and_then(|g| g.as_ref().map(|s| s.sh.seen.clone()))
        .unwrap_or_default()
}

/// The saved pairings: address and whether the peer's identity was proven.
/// Never the keys.
pub fn bonds() -> Vec<(Addr, bool)> {
    BT.try_lock()
        .and_then(|g| {
            g.as_ref().map(|s| {
                s.sh.bonds
                    .iter()
                    .map(|b| (b.addr, b.authenticated))
                    .collect()
            })
        })
        .unwrap_or_default()
}

// ── Requests ────────────────────────────────────────────────────────────────

/// Can the radio be used now?  The console asks before it says that it scans
/// (board, 2026-12-30: "scanning for 10 s" with no controller at all).
pub fn ready() -> Result<(), BtError> {
    if !switched_on() {
        return Err(BtError::Off);
    }
    up(|_| Ok(()))
}

/// Scan for `secs` seconds (1..=30) and return what was heard.
pub fn scan(secs: u64) -> Result<Vec<Seen>, BtError> {
    if !switched_on() {
        return Err(BtError::Off);
    }
    up(|s| {
        s.sh.seen.clear();
        s.env_host(|h, e| h.scan(true, true, e))
            .map_err(BtError::Stack)
    })?;
    let _ = wait(secs.clamp(1, 30) * 1000, |_| None::<()>);
    let _ = with(|s| {
        let _ = s.env_host(|h, e| h.scan(false, true, e));
        Ok(())
    });
    Ok(seen())
}

/// May a new link to this device be made?
fn may_connect(addr: &Addr) -> Result<(), BtError> {
    bt_policy::ask(|p| match p {
        InForce::None => Ok(()),
        InForce::Damaged => Err(BtError::PolicyDamaged),
        InForce::Policy(s) => s.policy.may_connect(sensor(addr)).map_err(BtError::Policy),
    })?;
    // The radio may still run, for an app that was open when it went off.
    switched_on().then_some(()).ok_or(BtError::Off)
}

/// `by_script`: the link goes with the script, however late it comes up.
pub fn connect(addr: &Addr, by_script: bool) -> Result<u8, BtError> {
    may_connect(addr)?;
    up(|s| {
        s.sh.conn_result = None;
        s.env_host(|h, e| h.connect(addr, e))
            .map_err(BtError::Stack)?;
        // Only now, with the lock still held: a refused request must not
        // claim the attempt that is already on its way.
        SCRIPT_LINKS.attempt(by_script);
        Ok(())
    })?;
    match wait(10_000, |s| s.sh.conn_result.take()) {
        Ok(Ok(conn)) => match may_connect(addr) {
            Ok(()) => {
                agent_link_clear(conn);
                if crate::kernel::python::script_origin_is_agent() && (conn as usize) < MAX_CONN {
                    AGENT_LINKS.fetch_or(1 << conn, Ordering::AcqRel);
                }
                Ok(conn)
            }
            // A policy came while it was on its way.
            Err(e) => {
                let _ = close(conn);
                Err(e)
            }
        },
        Ok(Err(status)) => Err(BtError::Hci(status)),
        Err(BtError::Off) => Err(BtError::Off),
        Err(_) => {
            // Not there: withdraw the attempt, and take its answer.
            let _ = with(|s| {
                let _ = s.env_host(|h, e| h.connect_cancel(e));
                Ok(())
            });
            if let Ok(Ok(late)) = wait(2_000, |s| s.sh.conn_result.take()) {
                // It came up after all, and the caller is told it did not:
                // nobody would know or close this link (2026-12-24).
                let _ = close(late);
            }
            Err(BtError::Timeout)
        }
    }
}

pub fn disconnect(conn: u8) -> Result<(), BtError> {
    if !agent_may_use(conn) {
        return Err(BtError::NoSuchConn);
    }
    close(conn)
}

/// The service's own close: no question whose link it is.
fn close(conn: u8) -> Result<(), BtError> {
    up(|s| {
        s.env_host(|h, e| h.disconnect(conn, e))
            .map_err(BtError::Stack)
    })?;
    // Past the link's own limit: a peer out of reach never confirms, and the
    // controller gives up after the supervision time (5 s, `le_create_conn`).
    wait(6_000, |s| s.host.conn(conn).is_none().then_some(()))
}

/// Close a link and say whether it is gone, whatever ended it.  A stack that
/// is off or not up has no link a script could use; a busy one is not asked,
/// so it counts as still open.
#[cfg(feature = "micropython")]
fn close_link(conn: u8) -> bool {
    let _ = close(conn);
    match up(|s| Ok(s.host.conn(conn).is_none())) {
        Ok(gone) => gone,
        Err(BtError::Off | BtError::NotUp(_)) => true,
        Err(_) => false,
    }
}

/// Interpreter reset: end what scripts connected, and drop what their devices
/// sent, whatever ended the link.  Empty = all of it is gone.
#[cfg(feature = "micropython")]
pub fn forget_script_links() -> Vec<ResetProblem> {
    let mut problems = Vec::new();
    // The attempt first: the link it may still become is closed below.
    if SCRIPT_LINKS.attempt_is_script() {
        let _ = up(|s| {
            s.env_host(|h, e| h.connect_cancel(e))
                .map_err(BtError::Stack)
        });
        let _ = wait(6_000, |_| (!SCRIPT_LINKS.attempt_is_script()).then_some(()));
        if SCRIPT_LINKS.attempt_is_script() {
            problems.push(ResetProblem::LinkAttempt);
        }
    }
    if let Err(c) = SCRIPT_LINKS.close_all(close_link) {
        problems.push(ResetProblem::Link(c));
    }
    let cleared = SCRIPT_LINKS.drop_traces(|c| {
        // Off = the state went with the stack.
        matches!(
            with(|s| {
                s.sh.forget_conn(c);
                Ok(())
            }),
            Ok(()) | Err(BtError::Off)
        )
    });
    if !cleared {
        problems.push(ResetProblem::BluetoothBusy);
    }
    problems
}

fn pair_wait(conn: u8) -> Result<Pairing, BtError> {
    // 35 s: just past the protocol's own 30 s limit.
    let r = wait(35_000, |s| {
        let p = s.sh.pair[conn as usize];
        (p != Pairing::Running).then_some(p)
    });
    // A pairing that just ended is saved now: this is the operator's own
    // command, a legal place for a file write.
    let _ = with(|s| {
        if s.sh.bonds_dirty {
            s.save_bonds();
        }
        Ok(())
    });
    r
}

/// Who pairs when nobody signed in: the signed policy.
pub const BY_POLICY: u32 = u32::MAX;
/// Who pairs, forgets or switches from an app holding `BluetoothManage`
/// (owner decision 2026-12-30).  Without a signed policy the capability is
/// the permission; under one an app counts as staff, never as the Admin: it
/// pairs only what the policy lets staff pair and pushes out no pairing.
pub const BY_APP: u32 = u32::MAX - 1;

fn is_admin(who: u32) -> bool {
    who != BY_POLICY && who != BY_APP
}

/// Asked before a pairing starts and again before it is saved.
fn policy_pairs(addr: &Addr, who: u32) -> Result<Code, BtError> {
    let admin = is_admin(who);
    let code = bt_policy::ask(|p| match p {
        InForce::None if admin || who == BY_APP => Ok(Code::Optional),
        InForce::None => Err(BtError::Policy(No::NeedsAdmin)),
        InForce::Damaged => Err(BtError::PolicyDamaged),
        InForce::Policy(s) => s
            .policy
            .may_pair(sensor(addr), admin)
            .map_err(BtError::Policy),
    })?;
    may_connect(addr)?;
    Ok(code)
}

fn may_pair(conn: u8, who: u32) -> Result<Code, BtError> {
    let admin = is_admin(who);
    let addr = link(conn)?.addr;
    let code = policy_pairs(&addr, who)?;
    // An Admin's new pairing takes the place of an old one; staff remove none.
    let room = |s: &mut Svc| Ok(s.sh.bonds.len() < MAX_BONDS || s.sh.saved(&addr).is_some());
    if !admin && !with(room)? {
        return Err(BtError::NoRoom);
    }
    Ok(code)
}

fn link(conn: u8) -> Result<nxbt::ConnInfo, BtError> {
    up(|s| {
        let mut c = s.host.conn(conn).ok_or(BtError::NoSuchConn)?;
        // Digits only the agent confirmed: not proven, like the saved bond.
        c.authenticated &= !s.sh.key_by_agent[conn as usize];
        Ok(c)
    })
}

/// Start pairing; returns when it ended or needs the operator.  `admin`: who
/// signed in for it; without one only the signed policy can allow it.
pub fn pair(conn: u8, admin: Option<u32>) -> Result<Pairing, BtError> {
    pair_as(conn, admin.unwrap_or(BY_POLICY))
}

/// `bluetooth.pair` of an app (`bt_ffi` checked capability and origin).
pub fn pair_by_app(conn: u8) -> Result<Pairing, BtError> {
    pair_as(conn, BY_APP)
}

fn pair_as(conn: u8, user_id: u32) -> Result<Pairing, BtError> {
    // The agent pairs (owner decision 2026-12-30), but only a device it
    // connected itself.
    if !agent_may_use(conn) {
        return Err(BtError::NoSuchConn);
    }
    let admin = is_admin(user_id).then_some(user_id);
    let need_code = may_pair(conn, user_id)? == Code::Required;
    up(|s| {
        let i = conn as usize;
        // The stack may already report while it starts.  When it refuses, the
        // pairing that is running keeps its state and its person.
        let before = (s.sh.pair[i], s.sh.may_evict[i], s.sh.pair_user[i]);
        let yes_before = s.sh.agent_yes[i];
        s.sh.pair[i] = Pairing::Running;
        s.sh.agent_yes[i] = false;
        s.sh.may_evict[i] = admin.is_some();
        s.sh.pair_user[i] = user_id;
        s.env_host(|h, e| h.pair(conn, need_code, e)).map_err(|r| {
            (s.sh.pair[i], s.sh.may_evict[i], s.sh.pair_user[i]) = before;
            s.sh.agent_yes[i] = yes_before;
            match r {
                Refused::Busy => BtError::Busy,
                r => BtError::Stack(r),
            }
        })
    })?;
    let r = pair_wait(conn);
    audit_pair(conn, user_id, &r);
    r
}

/// The operator's answer to `Confirm` (yes / no) or `Ask` (six digits).
pub fn pair_answer(conn: u8, yes: bool, digits: Option<u32>) -> Result<Pairing, BtError> {
    if !agent_may_use(conn) {
        return Err(BtError::NoSuchConn);
    }
    let user_id = up(|s| {
        let i = conn as usize;
        match (s.sh.pair.get(i).copied(), digits) {
            (Some(Pairing::Confirm(_)), None) => {
                // The agent's own yes: nobody compared the digits.  Where
                // the policy asks for a code a person answers (`bt confirm`
                // typed at the console); elsewhere the pairing is saved as
                // paired without a code (owner, 2026-12-30).
                if yes && crate::kernel::python::script_origin_is_agent() {
                    let addr = s.sh.peer[i].ok_or(BtError::NoSuchConn)?;
                    if policy_pairs(&addr, s.sh.pair_user[i])? == Code::Required {
                        return Err(BtError::Policy(No::NeedsCode));
                    }
                    s.sh.agent_yes[i] = true;
                    // Now, not at `Paired`: the link may report its new
                    // key first.  A pairing that fails leaves the link
                    // unproven until it is opened again.
                    s.sh.key_by_agent[i] = true;
                    s.sh.proven[i] = false;
                }
                s.sh.pair[i] = Pairing::Running;
                s.env_host(|h, e| h.pair_confirm(conn, yes, e))
                    .map_err(BtError::Stack)
            }
            (Some(Pairing::Ask), Some(d)) => {
                s.sh.pair[i] = Pairing::Running;
                s.env_host(|h, e| h.pair_passkey(conn, d, e))
                    .map_err(BtError::Stack)
            }
            _ => Err(BtError::BadArgument),
        }?;
        Ok(s.sh.pair_user[i])
    })?;
    let r = pair_wait(conn);
    audit_pair(conn, user_id, &r);
    r
}

/// True when the pairing on this connection was started by an app: an app
/// answers only its own, never one a person started at the console.
pub fn pairing_is_apps(conn: u8) -> bool {
    up(|s| Ok(s.sh.pair_user.get(conn as usize).copied() == Some(BY_APP))).unwrap_or(false)
}

/// After `Show`: wait for the other device's user to type the digits.
pub fn pair_continue(conn: u8) -> Result<Pairing, BtError> {
    if conn as usize >= MAX_CONN || !agent_may_use(conn) {
        return Err(BtError::NoSuchConn);
    }
    let user_id = up(|s| Ok(s.sh.pair_user[conn as usize]))?;
    let r = wait(35_000, |s| {
        let p = s.sh.pair[conn as usize];
        (!matches!(p, Pairing::Show(_) | Pairing::Running)).then_some(p)
    });
    let _ = with(|s| {
        if s.sh.bonds_dirty {
            s.save_bonds();
        }
        Ok(())
    });
    audit_pair(conn, user_id, &r);
    r
}

fn audit_pair(conn: u8, user_id: u32, r: &Result<Pairing, BtError>) {
    let (ok, what) = match r {
        Ok(Pairing::Done {
            authenticated: true,
        }) => (true, "paired authenticated"),
        Ok(Pairing::Done {
            authenticated: false,
        }) => (true, "paired unauthenticated"),
        Ok(Pairing::Failed(_)) | Err(_) => (false, "pairing failed"),
        // Waiting for the operator: the row is written when it ends.
        Ok(_) => return,
    };
    if with(|s| Ok(core::mem::take(&mut s.sh.evicted))).unwrap_or(false) {
        audit(
            user_id,
            "bluetooth/bond",
            AuditResult::Success,
            "an older pairing pushed out",
        );
    }
    audit_by(
        user_id,
        "bluetooth/bond",
        ok,
        what,
        &alloc::format!(" conn={conn}"),
    );
    if ok {
        crate::kernel::interaction_svc::bt_link("-", "paired");
    }
}

/// Remove a saved pairing for the signed-in Admin or `BY_APP`.  True when
/// there was one.
pub fn forget(addr: &Addr, user_id: u32) -> Result<bool, BtError> {
    let had = with(|s| {
        let n = s.sh.bonds.len();
        s.sh.bonds.retain(|b| b.addr.bytes != addr.bytes);
        let had = s.sh.bonds.len() != n;
        if had {
            s.sh.bonds_dirty = true;
            s.save_bonds();
        }
        Ok(had)
    })?;
    audit_by(user_id, "bluetooth/bond", had, "forget", "");
    Ok(had)
}

/// `bluetooth.forget` of an app.  Under a signed policy staff remove no
/// pairing, and an app counts as staff: refused there.
pub fn forget_by_app(addr: &Addr) -> Result<bool, BtError> {
    bt_policy::ask(|p| match p {
        InForce::None => Ok(()),
        InForce::Damaged => Err(BtError::PolicyDamaged),
        InForce::Policy(_) => Err(BtError::Policy(No::NeedsAdmin)),
    })?;
    forget(addr, BY_APP)
}

/// `bluetooth.on()` / `off()` of an app: the Admin's saved switch, set by
/// an app.  Under a signed policy the profile owns the switch: refused.
pub fn set_enabled_by_app(on: bool) -> Result<bool, BtError> {
    bt_policy::ask(|p| match p {
        InForce::None => Ok(()),
        InForce::Damaged => Err(BtError::PolicyDamaged),
        InForce::Policy(_) => Err(BtError::Policy(No::NeedsAdmin)),
    })?;
    Ok(set_enabled(on, BY_APP))
}

/// The one gate in front of everything that reads from or writes to a device.
fn usable(conn: u8) -> Result<(), BtError> {
    if conn as usize >= MAX_CONN || !agent_may_use(conn) {
        return Err(BtError::NoSuchConn);
    }
    if is_kept(conn) {
        return Ok(());
    }
    // The radio may still run, for another link that is in use.
    if !switched_on() {
        return Err(BtError::Off);
    }
    if bt_policy::damaged() {
        return Err(BtError::PolicyDamaged);
    }
    let Some(policy) = bt_policy::policy() else {
        return Ok(());
    };
    let c = link(conn)?;
    policy
        .may_connect(sensor(&c.addr))
        .map_err(BtError::Policy)?;
    let Err(no) = policy.may_use(c.encrypted, c.authenticated) else {
        return Ok(());
    };
    match with(|s| Ok(s.sh.saved(&c.addr).map(|b| b.authenticated)))? {
        Some(false) => return Err(BtError::PairedWithoutCode),
        Some(true) => {}
        None => return Err(BtError::Policy(no)),
    }
    // Right after `connect` the saved pairing is still being taken up.
    let up = wait(2_000, |s| match s.host.conn(conn) {
        None => Some(Err(BtError::NoSuchConn)),
        Some(c) => policy
            .may_use(
                c.encrypted,
                c.authenticated && !s.sh.key_by_agent[conn as usize],
            )
            .is_ok()
            .then_some(Ok(())),
    });
    match up {
        Err(BtError::Timeout) => Err(BtError::Policy(no)),
        r => r?,
    }
}

fn gatt_run<R>(
    conn: u8,
    start: impl FnOnce(&mut Host, &mut Env) -> Result<(), Refused>,
    take: impl FnOnce(&mut GattRes) -> R,
) -> Result<R, BtError> {
    usable(conn)?;
    up(|s| {
        s.sh.gatt[conn as usize] = GattRes::default();
        s.env_host(start).map_err(|r| match r {
            Refused::Busy => BtError::Busy,
            Refused::NoSuchConn => BtError::NoSuchConn,
            r => BtError::Stack(r),
        })
    })?;
    let done = wait(GATT_WAIT_MS, |s| s.sh.gatt[conn as usize].done.take())?;
    done.map_err(BtError::Att)?;
    with(|s| Ok(take(&mut s.sh.gatt[conn as usize])))
}

/// Longer than any request can run: after 30 s without an answer the stack
/// ends it and drops the link, so the stack's limit is the one that counts.
const GATT_WAIT_MS: u64 = 32_000;

/// Wait until the connection's start-up exchange is over, so a request
/// right after `connect` is not refused as busy.  No shorter limit of its
/// own: a Mac took 0.96 to 1.94 s for its first answer, and with the 2 s that
/// stood here some requests were refused (5 Plus, 2026-12-30).
fn settle(conn: u8) {
    let _ = wait(GATT_WAIT_MS, |s| {
        let idle = s.env_host(|h, _| h.conn(conn).is_none() || h.gatt_idle(conn));
        idle.then_some(())
    });
}

pub fn services(conn: u8) -> Result<Vec<Service>, BtError> {
    settle(conn);
    gatt_run(
        conn,
        |h, e| h.discover_services(conn, e),
        |g| core::mem::take(&mut g.services),
    )
}

pub fn characteristics(conn: u8, start: u16, end: u16) -> Result<Vec<Characteristic>, BtError> {
    settle(conn);
    gatt_run(
        conn,
        |h, e| h.discover_characteristics(conn, start, end, e),
        |g| core::mem::take(&mut g.chars),
    )
}

pub fn descriptors(conn: u8, start: u16, end: u16) -> Result<Vec<(u16, Uuid)>, BtError> {
    settle(conn);
    gatt_run(
        conn,
        |h, e| h.discover_descriptors(conn, start, end, e),
        |g| core::mem::take(&mut g.descs),
    )
}

pub fn read(conn: u8, handle: u16) -> Result<Vec<u8>, BtError> {
    settle(conn);
    gatt_run(
        conn,
        |h, e| h.read(conn, handle, e),
        |g| core::mem::take(&mut g.value),
    )
}

pub fn write(conn: u8, handle: u16, data: &[u8]) -> Result<(), BtError> {
    settle(conn);
    gatt_run(conn, |h, e| h.write(conn, handle, data, e), |_| ())
}

pub fn write_command(conn: u8, handle: u16, data: &[u8]) -> Result<(), BtError> {
    // The exchange decides how much fits into one packet.
    settle(conn);
    usable(conn)?;
    up(|s| {
        s.env_host(|h, e| h.write_command(conn, handle, data, e))
            .map_err(BtError::Stack)
    })
}

/// The next notification or indication of `conn` (`None` = any), oldest
/// first.
pub fn take_note(conn: Option<u8>) -> Option<(u8, u16, Vec<u8>)> {
    let mut g = BT.try_lock()?;
    let s = g.as_mut()?;
    let at =
        s.sh.notes
            .iter()
            .position(|n| conn.is_none_or(|c| c == n.0) && agent_may_use(n.0))?;
    s.sh.notes.remove(at)
}

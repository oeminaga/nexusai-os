//! The host stack against the simulated controller + peripheral, with
//! reference AES-128 and P-256 (the `aes` and `p256` crates).

use aes::cipher::{BlockEncrypt, KeyInit};
use nxbt::sim::{self, Cfg, Sim};
use nxbt::{crypto, Addr, Bond, Crypto, Env, Event, Gatt, Host, Io, IoCap, Pkt, State, Uuid};
use p256::elliptic_curve::sec1::ToSec1Point;

struct Ref(u64);

impl Crypto for Ref {
    fn aes128(&mut self, key: &[u8; 16], block: &mut [u8; 16]) {
        aes::Aes128::new(key.into()).encrypt_block(block.into());
    }
    fn random(&mut self, out: &mut [u8]) -> bool {
        // Deterministic xorshift: tests only.
        for b in out {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            *b = self.0 as u8;
        }
        true
    }
    fn p256_keypair(&mut self, sk: &mut [u8; 32], pk: &mut [u8; 64]) -> bool {
        loop {
            self.random(sk);
            if let Ok(s) = p256::SecretKey::from_slice(sk) {
                let e = s.public_key().to_sec1_point(false);
                pk.copy_from_slice(&e.as_bytes()[1..]);
                return true;
            }
        }
    }
    fn p256_dh(&mut self, sk: &[u8; 32], peer: &[u8; 64], out: &mut [u8; 32]) -> bool {
        let mut sec1 = [4u8; 65];
        sec1[1..].copy_from_slice(peer);
        let (Ok(p), Ok(s)) = (
            p256::PublicKey::from_sec1_bytes(&sec1),
            p256::SecretKey::from_slice(sk),
        ) else {
            return false;
        };
        let sh = p256::ecdh::diffie_hellman(s.to_nonzero_scalar(), p.as_affine());
        out.copy_from_slice(sh.raw_secret_bytes());
        true
    }
}

fn hex<const N: usize>(s: &str) -> [u8; N] {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    let mut o = [0u8; N];
    for i in 0..N {
        o[i] = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap();
    }
    o
}

// ── Toolbox against the specification's sample data (Vol 3 Part H App. D) ──

const U: &str = "20b003d2 f297be2c 5e2c83a7 e9f9a5b9 eff49111 acf4fddb cc030148 0e359de6";
const V: &str = "55188b3d 32f6bb9a 900afcfb eed4e72a 59cb9ac2 f19d7cfb 6b4fdd49 f47fc5fd";
const X: &str = "d5cb8454 d177733e ffffb2ec 712baeab";
const Y: &str = "a6e8e7cc 25a75f6e 216583f7 ff3dc4cf";
const DH: &str = "ec0234a3 57c8ad05 341010a6 0a397d9b 99796b13 b4f866f1 868d34f3 73bfa698";

#[test]
fn cmac_rfc4493() {
    let k = hex::<16>("2b7e1516 28aed2a6 abf71588 09cf4f3c");
    let m = hex::<64>(
        "6bc1bee2 2e409f96 e93d7e11 7393172a ae2d8a57 1e03ac9c 9eb76fac 45af8e51
         30c81c46 a35ce411 e5fbc119 1a0a52ef f69f2445 df4f9b17 ad2b417b e66c3710",
    );
    let mut c = Ref(1);
    assert_eq!(
        crypto::cmac(&mut c, &k, &[]),
        hex("bb1d6929 e9593728 7fa37d12 9b756746")
    );
    assert_eq!(
        crypto::cmac(&mut c, &k, &[&m[..16]]),
        hex("070a16b4 6b4d4144 f79bdd9d d04a287c")
    );
    assert_eq!(
        crypto::cmac(&mut c, &k, &[&m[..40]]),
        hex("dfa66747 de9ae630 30ca3261 1497c827")
    );
    // The same message in uneven parts.
    assert_eq!(
        crypto::cmac(&mut c, &k, &[&m[..5], &m[5..33], &m[33..]]),
        hex("51f0bebf 7e3b9d92 fc497417 79363cfe")
    );
}

#[test]
fn toolbox_sample_data() {
    let mut c = Ref(1);
    assert_eq!(
        crypto::f4(&mut c, &hex(U), &hex(V), &hex(X), 0),
        hex("f2c916f1 07a9bd1c f1eda1be a974872d")
    );
    let a1 = hex::<7>("00561237 37bfce");
    let a2 = hex::<7>("00a71370 2dcfc1");
    let (mac, ltk) = crypto::f5(&mut c, &hex(DH), &hex(X), &hex(Y), &a1, &a2);
    assert_eq!(mac, hex("2965f176 a1084a02 fd3f6a20 ce636e20"));
    assert_eq!(ltk, hex("69867911 69d7cd23 980522b5 94750a38"));
    let r = hex::<16>("12a3343b b453bb54 08da42d2 0c2d0fc8");
    assert_eq!(
        crypto::f6(&mut c, &mac, &hex(X), &hex(Y), &r, &[1, 1, 2], &a1, &a2),
        hex("e3c47398 9cd0e8c5 d26c0b09 da958f61")
    );
    assert_eq!(
        crypto::g2(&mut c, &hex(U), &hex(V), &hex(X), &hex(Y)),
        0x2f9e_d5ba % 1_000_000
    );
    let irk = hex::<16>("ec0234a3 57c8ad05 341010a6 0a397d9b");
    assert_eq!(
        crypto::ah(&mut c, &irk, &[0x70, 0x81, 0x94]),
        [0x0d, 0xfb, 0xaa]
    );
    // The address form of the same sample: prand 708194, hash 0dfbaa.
    let a = Addr::from_display(1, [0x70, 0x81, 0x94, 0x0d, 0xfb, 0xaa]);
    let mut wire = irk;
    wire.reverse();
    assert!(crypto::irk_matches(&mut c, &wire, &a));
    assert!(!crypto::irk_matches(
        &mut c,
        &wire,
        &Addr::from_display(1, [0x70, 0x81, 0x94, 0x0d, 0xfb, 0xab])
    ));
}

#[test]
fn p256_sample_data_and_bad_point() {
    // Private key A of the specification's P-256 sample gives public X = U.
    let sk = hex::<32>("3f49f6d4 a3c55f38 74c9b3e3 d2103f50 4aff607b eb40b799 5899b8a6 cd3c1abd");
    let skb = hex::<32>(V);
    let pa = p256::SecretKey::from_slice(&sk)
        .unwrap()
        .public_key()
        .to_sec1_point(false);
    assert_eq!(&pa.as_bytes()[1..33], &hex::<32>(U));
    let mut pk = [0u8; 64];
    pk.copy_from_slice(&pa.as_bytes()[1..]);
    let mut c = Ref(1);
    let mut dh = [0u8; 32];
    assert!(c.p256_dh(&skb, &pk, &mut dh));
    assert_eq!(dh, hex(DH));
    pk[63] ^= 1; // off the curve
    assert!(!c.p256_dh(&skb, &pk, &mut dh));
}

// ── Harness: host <-> simulated controller ──────────────────────────────────

#[derive(Default)]
struct Rec {
    /// Security Manager messages the host sent.
    smp: Vec<Vec<u8>>,
    to_ctl: Vec<(Pkt, Vec<u8>)>,
    log: Vec<String>,
    bonds: Vec<Bond>,
    value: Vec<u8>,
    notes: Vec<Vec<u8>>,
    services: Vec<(u16, u16, Uuid)>,
    chars: Vec<(u16, u16, u8, Uuid)>,
    descs: Vec<(u16, Uuid)>,
    digits: Option<u32>,
    last_bond: Option<Bond>,
    crypto: Option<Ref>,
}

impl Io for Rec {
    fn send(&mut self, kind: Pkt, data: &[u8]) {
        // ACL header, L2CAP length, channel 6 = Security Manager.
        if kind == Pkt::Acl && data.get(6..8) == Some(&[6, 0]) {
            self.smp.push(data[8..].to_vec());
        }
        self.to_ctl.push((kind, data.to_vec()));
    }
    fn event(&mut self, ev: Event<'_>) {
        let s = match ev {
            Event::Ready { .. } => "ready".into(),
            Event::Failed { opcode, status } => format!("failed {opcode:04x} {status:02x}"),
            Event::Adv {
                addr,
                data,
                connectable,
                ..
            } => {
                let name =
                    nxbt::att::adv_name(data).map(|n| String::from_utf8_lossy(n).into_owned());
                format!("adv {:?} {} {:?}", addr.kind, connectable, name)
            }
            Event::Connected { conn, .. } => format!("connected {conn}"),
            Event::ConnectFailed { status } => format!("connect-failed {status:02x}"),
            Event::Disconnected { conn, reason } => format!("disconnected {conn} {reason:02x}"),
            Event::PairingConfirm { digits, .. } => {
                self.digits = Some(digits);
                "confirm".into()
            }
            Event::PasskeyShow { digits, .. } => {
                self.digits = Some(digits);
                "show".into()
            }
            Event::PasskeyAsk { .. } => "ask".into(),
            Event::Paired { bond, .. } => {
                self.last_bond = Some(bond);
                format!("paired auth={}", bond.authenticated)
            }
            Event::PairingFailed { reason, .. } => format!("pairing-failed {reason:02x}"),
            Event::Encrypted { authenticated, .. } => format!("encrypted auth={authenticated}"),
            Event::EncryptionLost { .. } => "encryption-lost".into(),
            Event::BondRefused { status, .. } => format!("bond-refused {status:02x}"),
            Event::SecurityRequest { .. } => "security-request".into(),
            Event::Gatt { ev, .. } => match ev {
                Gatt::Mtu(m) => format!("mtu {m}"),
                Gatt::Service { start, end, uuid } => {
                    self.services.push((start, end, uuid));
                    return;
                }
                Gatt::Characteristic {
                    decl,
                    value,
                    props,
                    uuid,
                } => {
                    self.chars.push((decl, value, props, uuid));
                    return;
                }
                Gatt::Descriptor { handle, uuid } => {
                    self.descs.push((handle, uuid));
                    return;
                }
                Gatt::Value { offset, data, .. } => {
                    assert_eq!(offset as usize, self.value.len());
                    self.value.extend_from_slice(data);
                    return;
                }
                Gatt::Written { handle } => format!("written {handle}"),
                Gatt::Notification { data, .. } => {
                    self.notes.push(data.to_vec());
                    return;
                }
                Gatt::Indication { .. } => "indication".into(),
                Gatt::Done => "done".into(),
                Gatt::Error { handle, code } => format!("error {handle} {code:02x}"),
            },
        };
        self.log.push(s);
    }
    fn bond(&mut self, addr: &Addr) -> Option<Bond> {
        let c = self.crypto.as_mut().unwrap();
        self.bonds
            .iter()
            .find(|b| b.addr == *addr || crypto::irk_matches(c, &b.irk, addr))
            .copied()
    }
}

struct Bench {
    host: Host,
    sim: Sim,
    rec: Rec,
    hc: Ref,
    sc: Ref,
    now: u64,
    /// The controller answers "start encryption" with a failure.
    refuse_encryption: bool,
}

impl Bench {
    fn new(io: IoCap, cfg: Cfg) -> Self {
        let mut b = Self {
            host: Host::new(io),
            sim: Sim::new(cfg),
            rec: Rec {
                crypto: Some(Ref(99)),
                ..Default::default()
            },
            hc: Ref(7),
            sc: Ref(1234567),
            now: 1000,
            refuse_encryption: false,
        };
        b.host.start(&mut Env {
            io: &mut b.rec,
            crypto: &mut b.hc,
            now_ms: b.now,
        });
        b.run();
        assert_eq!(b.host.state(), State::Ready);
        assert_eq!(b.rec.log, ["ready"]);
        assert_eq!(b.host.addr().bytes, sim::HOST_ADDR);
        b.rec.log.clear();
        b
    }
    fn env(&mut self) -> (&mut Host, Env<'_>) {
        (
            &mut self.host,
            Env {
                io: &mut self.rec,
                crypto: &mut self.hc,
                now_ms: self.now,
            },
        )
    }
    /// Move packets both ways until nothing is left.
    fn run(&mut self) {
        let mut buf = [0u8; 600];
        for _ in 0..10_000 {
            let out: Vec<_> = self.rec.to_ctl.drain(..).collect();
            let mut moved = !out.is_empty();
            for (k, d) in out {
                if self.refuse_encryption && k == Pkt::Cmd && d[..2] == [0x19, 0x20] {
                    let status = [0x0F, 4, 0, 1, 0x19, 0x20];
                    let refused = [0x08, 4, 6, d[3], d[4], 0];
                    for ev in [status, refused] {
                        let (h, mut e) = self.env();
                        h.on_packet(Pkt::Evt, &ev, &mut e);
                    }
                    continue;
                }
                self.sim.from_host(k, &d, &mut self.sc);
            }
            self.sim.tick(self.now, &mut self.sc);
            while let Some((k, n)) = self.sim.pop(&mut buf) {
                moved = true;
                let (h, mut e) = (
                    &mut self.host,
                    Env {
                        io: &mut self.rec,
                        crypto: &mut self.hc,
                        now_ms: self.now,
                    },
                );
                h.on_packet(k, &buf[..n], &mut e);
            }
            let (h, mut e) = (
                &mut self.host,
                Env {
                    io: &mut self.rec,
                    crypto: &mut self.hc,
                    now_ms: self.now,
                },
            );
            h.tick(&mut e);
            if !moved && self.rec.to_ctl.is_empty() {
                return;
            }
        }
        panic!("the exchange never settled");
    }
    fn connect(&mut self) {
        let (h, mut e) = self.env();
        h.scan(true, true, &mut e).unwrap();
        self.run();
        let peer = self.sim.peer_addr();
        let (h, mut e) = self.env();
        h.connect(&peer, &mut e).unwrap();
        self.run();
        assert!(
            self.rec.log.iter().any(|l| l == "connected 0"),
            "{:?}",
            self.rec.log
        );
        assert!(!self.host.scanning());
    }
    fn take(&mut self) -> Vec<String> {
        std::mem::take(&mut self.rec.log)
    }
}

#[test]
fn scan_connect_discover_read_notify() {
    let mut b = Bench::new(IoCap::KeyboardDisplay, Cfg::new());
    b.connect();
    assert_eq!(
        b.take(),
        ["adv 0 true Some(\"NX-HRM\")", "connected 0", "mtu 64"]
    );
    assert_eq!(b.host.conn(0).unwrap().mtu, 64);

    let (h, mut e) = b.env();
    h.discover_services(0, &mut e).unwrap();
    assert_eq!(h.read(0, 3, &mut e), Err(nxbt::Refused::Busy));
    b.run();
    assert_eq!(b.take(), ["done"]);
    assert_eq!(
        b.rec.services,
        [
            (1, 3, Uuid::U16(0x1800)),
            (4, 9, Uuid::U16(0x180D)),
            (10, 0xFFFF, Uuid::U128(sim::SIM_SERVICE))
        ]
    );

    let (h, mut e) = b.env();
    h.discover_characteristics(0, 1, 0xFFFF, &mut e).unwrap();
    b.run();
    assert_eq!(b.take(), ["done"]);
    assert_eq!(b.rec.chars.len(), 4);
    assert_eq!(b.rec.chars[1], (5, 6, 0x10, Uuid::U16(0x2A37)));
    assert_eq!(b.rec.chars[3], (11, 12, 0x0A, Uuid::U128(sim::SIM_RECORD)));

    let (h, mut e) = b.env();
    h.discover_descriptors(0, 7, 7, &mut e).unwrap();
    b.run();
    assert_eq!(b.rec.descs, [(7, Uuid::U16(0x2902))]);
    assert_eq!(b.take(), ["done"]);

    let (h, mut e) = b.env();
    h.read(0, 3, &mut e).unwrap();
    b.run();
    assert_eq!(b.rec.value, b"NX-HRM");
    assert_eq!(b.take(), ["done"]);

    // Subscribe: notifications arrive once a second.
    let (h, mut e) = b.env();
    h.write(0, 7, &[1, 0], &mut e).unwrap();
    b.run();
    assert_eq!(b.take(), ["written 7", "done"]);
    for _ in 0..3 {
        b.now += 1000;
        b.run();
    }
    assert!(b.rec.notes.len() >= 3);
    assert_eq!(b.rec.notes[0][..1], [0]);

    // The protected record is refused on a plain link.
    let (h, mut e) = b.env();
    h.read(0, 12, &mut e).unwrap();
    b.run();
    assert_eq!(b.take(), ["error 12 0f"]);

    let (h, mut e) = b.env();
    h.disconnect(0, &mut e).unwrap();
    b.run();
    assert_eq!(b.take(), ["disconnected 0 16"]);
    assert!(b.host.conn(0).is_none());
}

fn pair(io: IoCap, cfg: Cfg) -> Bench {
    let mut b = Bench::new(io, cfg);
    b.connect();
    b.take();
    let (h, mut e) = b.env();
    h.pair(0, false, &mut e).unwrap();
    b.run();
    b
}

#[test]
fn just_works_bonds_unauthenticated_and_long_values() {
    let mut b = pair(IoCap::KeyboardDisplay, Cfg::new());
    assert_eq!(b.take(), ["encrypted auth=false", "paired auth=false"]);
    let bond = b.rec.last_bond.unwrap();
    assert_eq!(bond.addr, Addr::new(0, sim::PEER_ADDR));
    assert_eq!(bond.irk, sim::PEER_IRK);
    assert!(b.sim.encrypted);

    // Long read (300 bytes at MTU 64) and a long write with echo checks.
    let (h, mut e) = b.env();
    h.read(0, 12, &mut e).unwrap();
    b.run();
    assert_eq!(b.take(), ["done"]);
    assert_eq!(b.rec.value, b.sim.record());
    assert_eq!(b.rec.value.len(), 300);
    let data: Vec<u8> = (0..200u32).map(|i| (i * 7) as u8).collect();
    let (h, mut e) = b.env();
    h.write(0, 12, &data, &mut e).unwrap();
    b.run();
    assert_eq!(b.take(), ["written 12", "done"]);
    assert_eq!(b.sim.record(), &data[..]);
}

#[test]
fn numeric_comparison_yes_and_no() {
    let mut cfg = Cfg::new();
    cfg.io = 1;
    let mut b = pair(IoCap::KeyboardDisplay, cfg);
    assert_eq!(b.take(), ["confirm"]);
    assert!(b.rec.digits.unwrap() < 1_000_000);
    assert!(b.host.conn(0).unwrap().pairing);
    let (h, mut e) = b.env();
    h.pair_confirm(0, true, &mut e).unwrap();
    b.run();
    assert_eq!(b.take(), ["encrypted auth=true", "paired auth=true"]);

    // The controller says the link is no longer encrypted: whoever goes by
    // the events has to hear it.
    let handle = b.host.conn(0).unwrap().handle.to_le_bytes();
    let off = [0x08, 4, 0, handle[0], handle[1], 0];
    let (h, mut e) = b.env();
    h.on_packet(Pkt::Evt, &off, &mut e);
    assert_eq!(b.take(), ["encryption-lost"]);
    assert!(!b.host.conn(0).unwrap().encrypted);

    // Paired again on a link that is encrypted, and the encryption fails.
    let mut b = pair(IoCap::KeyboardDisplay, cfg);
    let (h, mut e) = b.env();
    h.pair_confirm(0, true, &mut e).unwrap();
    b.run();
    let (h, mut e) = b.env();
    h.pair(0, false, &mut e).unwrap();
    b.run();
    b.take();
    b.refuse_encryption = true;
    let (h, mut e) = b.env();
    h.pair_confirm(0, true, &mut e).unwrap();
    b.run();
    assert!(b.take().contains(&"encryption-lost".into()));
    assert!(!b.host.conn(0).unwrap().encrypted);
    assert!(!b.host.conn(0).unwrap().authenticated);

    let mut b = pair(IoCap::KeyboardDisplay, cfg);
    b.take();
    let (h, mut e) = b.env();
    h.pair_confirm(0, false, &mut e).unwrap();
    b.run();
    assert_eq!(b.take(), ["pairing-failed 0c"]);
    assert!(!b.sim.encrypted);
    assert_eq!(b.sim.ltk_asked, 0);
}

#[test]
fn passkey_typed_here_right_and_wrong() {
    let mut cfg = Cfg::new();
    cfg.io = 0; // the peripheral only displays
    let mut b = pair(IoCap::KeyboardDisplay, cfg);
    assert_eq!(b.take(), ["ask"]);
    let (h, mut e) = b.env();
    h.pair_passkey(0, 123_456, &mut e).unwrap();
    b.run();
    assert_eq!(b.take(), ["encrypted auth=true", "paired auth=true"]);

    let mut b = pair(IoCap::KeyboardDisplay, cfg);
    b.take();
    let (h, mut e) = b.env();
    h.pair_passkey(0, 123_457, &mut e).unwrap();
    b.run();
    // One wrong bit is caught in the first round by one side or the other.
    assert_eq!(b.take(), ["pairing-failed 04"]);
    assert!(!b.sim.encrypted);
}

#[test]
fn passkey_shown_here() {
    let mut cfg = Cfg::new();
    cfg.io = 2; // the peripheral only has keys
    let mut b = pair(IoCap::KeyboardDisplay, cfg);
    assert_eq!(b.take(), ["show"]);
    let d = b.rec.digits.unwrap();
    b.sim.enter_passkey(d, &mut b.sc);
    b.run();
    assert_eq!(b.take(), ["encrypted auth=true", "paired auth=true"]);
}

#[test]
fn legacy_pairing_and_short_keys_are_refused() {
    let mut cfg = Cfg::new();
    cfg.legacy = true;
    let mut b = pair(IoCap::KeyboardDisplay, cfg);
    assert_eq!(b.take(), ["pairing-failed 03"]);
    assert_eq!(b.sim.ltk_asked, 0);
    let mut cfg = Cfg::new();
    cfg.short_key = true;
    let mut b = pair(IoCap::KeyboardDisplay, cfg);
    assert_eq!(b.take(), ["pairing-failed 06"]);
}

/// The identity address is the peer's claim and the bond is stored under
/// it.  A peer on a public address naming another address gets no bond.
/// A peer on a private address that resolves with the key it sent may name
/// any identity (that is how the protocol works): the caller that keeps the
/// bonds must therefore never replace a saved one (`kernel/bt_svc.rs`).
#[test]
fn an_identity_the_link_does_not_prove_is_refused() {
    let mut cfg = Cfg::new();
    cfg.fake_identity = true;
    let mut b = pair(IoCap::KeyboardDisplay, cfg);
    let log = b.take();
    assert!(log.contains(&"pairing-failed fb".to_string()), "{log:?}");
    assert!(b.rec.last_bond.is_none());

    cfg.private = true;
    let mut b = pair(IoCap::KeyboardDisplay, cfg);
    b.take();
    assert_eq!(
        b.rec.last_bond.unwrap().addr,
        Addr::new(0, [0x99, 0x88, 0x77, 0x66, 0x55, 0x44])
    );
}

#[test]
fn bond_reused_on_reconnect_with_a_private_address_and_refused_when_forgotten() {
    let mut cfg = Cfg::new();
    cfg.private = true;
    cfg.io = 1;
    let mut b = Bench::new(IoCap::KeyboardDisplay, cfg);
    b.connect();
    let (h, mut e) = b.env();
    h.pair(0, false, &mut e).unwrap();
    b.run();
    let (h, mut e) = b.env();
    h.pair_confirm(0, true, &mut e).unwrap();
    b.run();
    let bond = b.rec.last_bond.unwrap();
    // Stored under the identity address, not the private one in use.
    assert_eq!(bond.addr, Addr::new(0, sim::PEER_ADDR));
    assert!(b.sim.peer_addr().is_resolvable());
    b.rec.bonds.push(bond);
    let (h, mut e) = b.env();
    h.disconnect(0, &mut e).unwrap();
    b.run();
    b.take();

    // A new private address; the bond is found through the IRK.
    b.connect();
    let log = b.take();
    assert!(log.contains(&"encrypted auth=true".to_string()), "{log:?}");
    assert!(b.sim.encrypted);

    let (h, mut e) = b.env();
    h.disconnect(0, &mut e).unwrap();
    b.run();
    b.sim.forget_bond();
    b.take();
    b.connect();
    let log = b.take();
    assert!(log.contains(&"bond-refused 06".to_string()), "{log:?}");
    // Never a silent new pairing.
    assert!(!b.host.conn(0).unwrap().pairing);
}

#[test]
fn silent_controller_fails_and_att_timeout_drops_the_link() {
    let mut rec = Rec::default();
    let mut c = Ref(1);
    let mut h = Host::new(IoCap::NoInputNoOutput);
    h.start(&mut Env {
        io: &mut rec,
        crypto: &mut c,
        now_ms: 0,
    });
    h.tick(&mut Env {
        io: &mut rec,
        crypto: &mut c,
        now_ms: 1999,
    });
    assert_eq!(h.state(), State::Starting);
    h.tick(&mut Env {
        io: &mut rec,
        crypto: &mut c,
        now_ms: 2000,
    });
    assert_eq!(h.state(), State::Failed);
    assert_eq!(rec.log, ["failed 0c03 ff"]);

    let mut b = Bench::new(IoCap::KeyboardDisplay, Cfg::new());
    b.connect();
    b.take();
    let (h, mut e) = b.env();
    h.read(0, 3, &mut e).unwrap();
    b.rec.to_ctl.clear(); // the request never reaches the peer
    b.now += 30_000;
    b.run();
    assert_eq!(b.take(), ["error 0 ff", "disconnected 0 16"]);
}

#[test]
fn garbage_from_the_controller_never_panics() {
    let mut b = Bench::new(IoCap::KeyboardDisplay, Cfg::new());
    b.connect();
    let mut x = 0x1234_5678_9abc_def0u64;
    let mut buf = [0u8; 300];
    for round in 0..20_000 {
        for v in buf.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *v = x as u8;
        }
        let n = (x >> 40) as usize % 300;
        if round % 2 == 0 && n >= 4 {
            // A well-formed ACL header on the live handle, random L2CAP.
            buf[0] = 0x40;
            buf[1] = if round % 4 == 0 { 0x20 } else { 0x10 };
            buf[2] = (n - 4) as u8;
            buf[3] = 0;
            if round % 6 == 0 {
                buf[4] = (n.saturating_sub(8)) as u8;
                buf[5] = 0;
                buf[6] = [4, 5, 6][round % 3];
                buf[7] = 0;
            }
        }
        let kind = if round % 2 == 0 { Pkt::Acl } else { Pkt::Evt };
        let (h, mut e) = b.env();
        h.on_packet(kind, &buf[..n], &mut e);
        b.rec.to_ctl.clear();
        b.rec.log.clear();
        if b.host.state() != State::Ready {
            let (h, mut e) = b.env();
            h.start(&mut e);
            b.run();
        }
    }
}

/// A pairing that must show six digits, with a peer of this capability.
fn pair_with_code(io: u8) -> Bench {
    let mut b = Bench::new(IoCap::KeyboardDisplay, Cfg { io, ..Cfg::new() });
    b.connect();
    b.take();
    let (h, mut e) = b.env();
    h.pair(0, true, &mut e).unwrap();
    b.run();
    b
}

#[test]
fn a_required_code_ends_just_works_before_a_key() {
    let mut b = pair_with_code(3);
    let reason = nxbt::smp_reason::CODE_REQUIRED;
    let log = b.take();
    assert_eq!(log, [format!("pairing-failed {reason:02x}")]);
    assert!(b.rec.last_bond.is_none());
    let sent: Vec<u8> = b.rec.smp.iter().map(|m| m[0]).collect();
    assert_eq!(sent, [0x01, 0x05], "request, failed, and no public key");
    assert_eq!(b.rec.smp[1], [0x05, 0x03]);
    assert!(!b.host.conn(0).unwrap().encrypted);

    // The link is usable for a pairing that may go without.
    let (h, mut e) = b.env();
    h.pair(0, false, &mut e).unwrap();
    b.run();
    assert_eq!(b.take(), ["encrypted auth=false", "paired auth=false"]);
}

#[test]
fn a_required_code_lets_a_peer_with_a_display_pair() {
    let mut b = pair_with_code(1);
    let (h, mut e) = b.env();
    h.pair_confirm(0, true, &mut e).unwrap();
    b.run();
    assert!(b.rec.last_bond.unwrap().authenticated);
    assert!(b.host.conn(0).unwrap().authenticated);
}

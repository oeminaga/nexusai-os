// SPDX-License-Identifier: GPL-2.0-only
//! SAE (WPA3-Personal) and OWE (Enhanced Open) on ECC group 19 / P-256
//! (2026-12-17, pure, host-tested against IEEE 802.11-2020 Annex J.10 in
//! `tests/wifi_security_tests.rs`; BOARD-UNVERIFIED as part of the
//! RTL8852BE Wi-Fi path).
//!
//! SAE (12.4): password element by hunting-and-pecking (12.4.4.2.2, 40
//! rounds) or hash-to-element (12.4.4.2.3, RFC 9380 simplified SWU with
//! z = -10), commit (scalar + element), K = rand * (peer_scalar * PWE +
//! peer_element), KCK | PMK = KDF-SHA256(keyseed, "SAE KCK and PMK",
//! (scalar + peer_scalar) mod r), confirm = HMAC-SHA256(KCK, ...).
//! Only group 19 is offered: it is the one WPA3 mandates.
//!
//! OWE (RFC 8110 / 12.4.x): ECDH on P-256, PMK = HKDF-SHA256 over the
//! shared x coordinate with salt C | A | group, PMKID = SHA-256(C | A)
//! truncated to 128 bits.
//!
//! Field arithmetic modulo p uses `crypto-bigint` (through `p256`); point
//! arithmetic uses `p256`.  Side channels are out of scope (SECURITY.md):
//! hunting-and-pecking runs all 40 rounds, but the square-root test is the
//! library's decompression and is not claimed to be constant time.

use super::wifi_crypto::{hkdf_expand, hkdf_extract, hmac_sha256, kdf_sha256};
use p256::elliptic_curve::bigint::{NonZero, Odd, U256};
use p256::elliptic_curve::sec1::{FromSec1Point, ToSec1Point};
use p256::elliptic_curve::PrimeField;
use p256::{AffinePoint, ProjectivePoint, Scalar};

pub const GROUP: u16 = 19;
/// Prime / order length in octets.
pub const LEN: usize = 32;
/// Hunting-and-pecking rounds (12.4.4.2.2 k; hostapd uses 40).
pub const HNP_ROUNDS: u8 = 40;

const P_HEX: &str = "ffffffff00000001000000000000000000000000ffffffffffffffffffffffff";
const R_HEX: &str = "ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551";
const B_HEX: &str = "5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b";

fn p() -> NonZero<U256> {
    NonZero::<U256>::from_be_hex(P_HEX)
}
fn p_odd() -> Odd<U256> {
    Odd::<U256>::from_be_hex(P_HEX)
}
fn r() -> NonZero<U256> {
    NonZero::<U256>::from_be_hex(R_HEX)
}

fn be(x: &U256) -> [u8; 32] {
    let e = x.to_be_bytes();
    let mut o = [0u8; 32];
    o.copy_from_slice(e.as_ref());
    o
}
fn u(b: &[u8]) -> U256 {
    U256::from_be_slice(b)
}

// Field ops mod p.
fn fmul(a: &U256, b: &U256) -> U256 {
    a.mul_mod(b, &p())
}
fn fadd(a: &U256, b: &U256) -> U256 {
    a.add_mod(b, &p())
}
fn fneg(a: &U256) -> U256 {
    a.neg_mod(&p())
}
fn finv(a: &U256) -> Option<U256> {
    Option::from(a.invert_odd_mod(&p_odd()))
}
fn lsb(b: &[u8; 32]) -> u8 {
    b[31] & 1
}

/// A point on P-256 that is not the identity, as x | y (big endian).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Point(pub [u8; 64]);

impl Point {
    fn from_affine(a: &AffinePoint) -> Option<Point> {
        let e = a.to_sec1_point(false);
        let x = e.x()?;
        let y = e.y()?;
        let mut o = [0u8; 64];
        o[..32].copy_from_slice(x);
        o[32..].copy_from_slice(y);
        Some(Point(o))
    }
    fn from_proj(p: &ProjectivePoint) -> Option<Point> {
        Point::from_affine(&p.to_affine())
    }
    /// Decode x | y, checking the point is on the curve.
    pub fn decode(b: &[u8]) -> Option<Point> {
        if b.len() != 64 {
            return None;
        }
        let mut s = [0u8; 65];
        s[0] = 4;
        s[1..].copy_from_slice(b);
        let a = AffinePoint::from_sec1_bytes(&s).ok()?;
        Point::from_affine(&a)
    }
    /// The point with x coordinate `x` whose y has parity `odd`; `None`
    /// when x is not a coordinate of a curve point.
    fn from_x(x: &[u8; 32], odd: u8) -> Option<Point> {
        let mut s = [0u8; 33];
        s[0] = 2 | (odd & 1);
        s[1..].copy_from_slice(x);
        let a = AffinePoint::from_sec1_bytes(&s).ok()?;
        Point::from_affine(&a)
    }
    fn proj(&self) -> ProjectivePoint {
        let mut s = [0u8; 65];
        s[0] = 4;
        s[1..].copy_from_slice(&self.0);
        let a = AffinePoint::from_sec1_bytes(&s).expect("checked point");
        ProjectivePoint::from(a)
    }
    pub fn x(&self) -> [u8; 32] {
        let mut o = [0u8; 32];
        o.copy_from_slice(&self.0[..32]);
        o
    }
}

/// Scalar from 32 big-endian octets, `None` when >= r.
fn scalar(b: &[u8; 32]) -> Option<Scalar> {
    Option::from(Scalar::from_repr((*b).into()))
}

fn mul(s: &[u8; 32], pt: &Point) -> Option<Point> {
    Point::from_proj(&(pt.proj() * scalar(s)?))
}

fn add(a: &Point, b: &Point) -> Option<Point> {
    Point::from_proj(&(a.proj() + b.proj()))
}

fn neg(a: &Point) -> Point {
    let mut y = [0u8; 32];
    y.copy_from_slice(&a.0[32..]);
    let ny = be(&fneg(&u(&y)));
    let mut o = a.0;
    o[32..].copy_from_slice(&ny);
    Point(o)
}

fn max_min(a: [u8; 6], b: [u8; 6]) -> [u8; 12] {
    let (hi, lo) = if a > b { (a, b) } else { (b, a) };
    let mut o = [0u8; 12];
    o[..6].copy_from_slice(&hi);
    o[6..].copy_from_slice(&lo);
    o
}

/// Password element by hunting-and-pecking (12.4.4.2.2).
pub fn pwe_hnp(sta_a: [u8; 6], sta_b: [u8; 6], password: &[u8]) -> Option<Point> {
    let key = max_min(sta_a, sta_b);
    let prime = be(&p().get());
    let mut found: Option<([u8; 32], [u8; 32])> = None;
    for counter in 1..=HNP_ROUNDS {
        let seed = hmac_sha256(&key, &[password, &[counter]]);
        let mut val = [0u8; 32];
        kdf_sha256(&seed, b"SAE Hunting and Pecking", &[&prime], &mut val);
        if u(&val).cmp_vartime(&p().get()) != core::cmp::Ordering::Less {
            continue;
        }
        // Every round does the same work whether or not a point was found
        // already (12.4.4.2.2: a loop that stops early leaks the password
        // through timing - Dragonblood).
        let on_curve = Point::from_x(&val, 0).is_some();
        if found.is_none() && on_curve {
            found = Some((val, seed));
        }
    }
    let (x, seed) = found?;
    Point::from_x(&x, lsb(&seed))
}

/// Simplified SWU map (RFC 9380 6.6.2 as 12.4.4.2.3 uses it), z = -10,
/// a = -3: returns the point with LSB(y) == LSB(u).
fn sswu(u_: &U256) -> Option<Point> {
    let a = fneg(&U256::from_u64(3));
    let b = U256::from_be_hex(B_HEX);
    let z = fneg(&U256::from_u64(10));
    let u2 = fmul(u_, u_);
    let zu2 = fmul(&z, &u2);
    // m = z^2 u^4 + z u^2
    let m = fadd(&fmul(&zu2, &zu2), &zu2);
    let x1 = match finv(&m) {
        // m == 0: x1 = b / (z a)
        None => fmul(&b, &finv(&fmul(&z, &a))?),
        // x1 = (-b / a) (1 + 1/m)
        Some(t) => fmul(&fmul(&fneg(&b), &finv(&a)?), &fadd(&U256::ONE, &t)),
    };
    let x2 = fmul(&zu2, &x1);
    let odd = lsb(&be(u_));
    Point::from_x(&be(&x1), odd).or_else(|| Point::from_x(&be(&x2), odd))
}

/// 48 octets (len(p) + len(p)/2) reduced modulo p.
fn reduce48_mod_p(v: &[u8; 48]) -> U256 {
    let mut h = [0u8; 32];
    h[16..].copy_from_slice(&v[..16]);
    let hi = u(&h);
    let lo = u(&v[16..]);
    U256::rem_wide((lo, hi), &p())
}

/// PT for hash-to-element (12.4.4.2.3): independent of the MAC addresses,
/// so it can be computed once per (SSID, password, identifier).
pub fn derive_pt(ssid: &[u8], password: &[u8], identifier: &[u8]) -> Option<Point> {
    let seed = hkdf_extract(ssid, &[password, identifier]);
    let mut v = [0u8; 48];
    hkdf_expand(&seed, b"SAE Hash to Element u1 P1", &mut v);
    let p1 = sswu(&reduce48_mod_p(&v))?;
    hkdf_expand(&seed, b"SAE Hash to Element u2 P2", &mut v);
    let p2 = sswu(&reduce48_mod_p(&v))?;
    add(&p1, &p2)
}

/// PWE from PT (12.4.4.2.3): val = HKDF-Extract(0^32, max || min) mod
/// (r - 1) + 1; PWE = val * PT.
pub fn pwe_from_pt(pt: &Point, sta_a: [u8; 6], sta_b: [u8; 6]) -> Option<Point> {
    let h = hkdf_extract(&[0u8; 32], &[&max_min(sta_a, sta_b)]);
    let rm1 = NonZero::new(r().get().wrapping_sub(&U256::ONE)).into_option()?;
    let val = u(&h).rem_vartime(&rm1).wrapping_add(&U256::ONE);
    mul(&be(&val), pt)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaeError {
    /// Peer scalar out of range or element not on the curve.
    BadCommit,
    /// The peer reflected our own commit.
    Reflection,
    /// K is the identity.
    BadSecret,
    BadConfirm,
}

/// One side of an SAE exchange after the password element is known.
pub struct Sae {
    pwe: Point,
    rand: [u8; 32],
    pub scalar: [u8; 32],
    pub element: Point,
    pub kck: [u8; 32],
    pub pmk: [u8; 32],
    pub pmkid: [u8; 16],
    peer_scalar: [u8; 32],
    peer_element: Option<Point>,
}

impl Sae {
    /// Commit from `rand` and `mask` (each 32 random octets; reduced into
    /// [2, r) by the caller retrying when this returns `None`).
    pub fn commit(pwe: Point, rand: [u8; 32], mask: [u8; 32]) -> Option<Sae> {
        let rr = u(&rand);
        let mm = u(&mask);
        let one = U256::ONE;
        if rr.cmp_vartime(&r().get()) != core::cmp::Ordering::Less
            || mm.cmp_vartime(&r().get()) != core::cmp::Ordering::Less
            || rr.cmp_vartime(&one) != core::cmp::Ordering::Greater
            || mm.cmp_vartime(&one) != core::cmp::Ordering::Greater
        {
            return None;
        }
        let s = rr.add_mod(&mm, &r());
        if s.cmp_vartime(&one) != core::cmp::Ordering::Greater {
            return None;
        }
        let element = neg(&mul(&mask, &pwe)?);
        Some(Sae {
            pwe,
            rand,
            scalar: be(&s),
            element,
            kck: [0; 32],
            pmk: [0; 32],
            pmkid: [0; 16],
            peer_scalar: [0; 32],
            peer_element: None,
        })
    }

    /// Commit body after the group: scalar | element (96 octets).
    pub fn commit_fields(&self) -> [u8; 96] {
        let mut o = [0u8; 96];
        o[..32].copy_from_slice(&self.scalar);
        o[32..].copy_from_slice(&self.element.0);
        o
    }

    /// Process the peer's scalar | element and derive KCK, PMK, PMKID.
    /// Whether `fields` (scalar + element) is the peer commit the keys
    /// were derived from.
    pub fn peer_is(&self, fields: &[u8]) -> bool {
        fields.len() == 96
            && fields[..32] == self.peer_scalar
            && self.peer_element.is_some_and(|p| p.0[..] == fields[32..])
    }

    pub fn process_peer(&mut self, fields: &[u8]) -> Result<(), SaeError> {
        if fields.len() != 96 {
            return Err(SaeError::BadCommit);
        }
        let mut ps = [0u8; 32];
        ps.copy_from_slice(&fields[..32]);
        let psu = u(&ps);
        if psu.cmp_vartime(&U256::ONE) != core::cmp::Ordering::Greater
            || psu.cmp_vartime(&r().get()) != core::cmp::Ordering::Less
        {
            return Err(SaeError::BadCommit);
        }
        let pe = Point::decode(&fields[32..]).ok_or(SaeError::BadCommit)?;
        if ps == self.scalar && pe == self.element {
            return Err(SaeError::Reflection);
        }
        // K = rand * (peer_scalar * PWE + peer_element)
        let t = mul(&ps, &self.pwe).ok_or(SaeError::BadSecret)?;
        let t = add(&t, &pe).ok_or(SaeError::BadSecret)?;
        let k = mul(&self.rand, &t).ok_or(SaeError::BadSecret)?;
        let keyseed = hmac_sha256(&[0u8; 32], &[&k.x()]);
        let sum = be(&u(&self.scalar).add_mod(&psu, &r()));
        let mut kp = [0u8; 64];
        kdf_sha256(&keyseed, b"SAE KCK and PMK", &[&sum], &mut kp);
        self.kck.copy_from_slice(&kp[..32]);
        self.pmk.copy_from_slice(&kp[32..]);
        self.pmkid.copy_from_slice(&sum[..16]);
        self.peer_scalar = ps;
        self.peer_element = Some(pe);
        Ok(())
    }

    fn cn(&self, send_confirm: u16, own_first: bool) -> [u8; 32] {
        let pe = self.peer_element.map(|p| p.0).unwrap_or([0; 64]);
        let sc = send_confirm.to_le_bytes();
        if own_first {
            hmac_sha256(
                &self.kck,
                &[&sc, &self.scalar, &self.element.0, &self.peer_scalar, &pe],
            )
        } else {
            hmac_sha256(
                &self.kck,
                &[&sc, &self.peer_scalar, &pe, &self.scalar, &self.element.0],
            )
        }
    }

    /// Our confirm field (12.4.5.5).
    pub fn confirm(&self, send_confirm: u16) -> [u8; 32] {
        self.cn(send_confirm, true)
    }

    /// Check the peer's send-confirm | confirm.
    pub fn verify_confirm(&self, body: &[u8]) -> Result<(), SaeError> {
        if body.len() != 34 || self.peer_element.is_none() {
            return Err(SaeError::BadConfirm);
        }
        let sc = u16::from_le_bytes([body[0], body[1]]);
        let want = self.cn(sc, false);
        let mut d = 0u8;
        for i in 0..32 {
            d |= want[i] ^ body[2 + i];
        }
        if d == 0 {
            Ok(())
        } else {
            Err(SaeError::BadConfirm)
        }
    }
}

// ── OWE (RFC 8110) ───────────────────────────────────────────────────

/// Our OWE key pair: secret scalar and public x coordinate.
pub struct OweKey {
    secret: [u8; 32],
    pub public_x: [u8; 32],
}

impl OweKey {
    /// From 32 random octets; `None` when the value is not a valid scalar.
    pub fn new(secret: [u8; 32]) -> Option<OweKey> {
        let s = scalar(&secret)?;
        if s == Scalar::ZERO {
            return None;
        }
        let pt = Point::from_proj(&(ProjectivePoint::GENERATOR * s))?;
        Some(OweKey {
            secret,
            public_x: pt.x(),
        })
    }

    /// PMK and PMKID from the AP's public x coordinate (RFC 8110 4.4).
    pub fn derive(&self, ap_x: &[u8; 32]) -> Option<([u8; 32], [u8; 16])> {
        self.derive_ordered(&self.public_x, ap_x, ap_x)
    }

    /// The AP's side of the same derivation (the host tests' simulated AP).
    #[cfg(test)]
    pub fn derive_as_ap(&self, sta_x: &[u8; 32]) -> Option<([u8; 32], [u8; 16])> {
        self.derive_ordered(sta_x, &self.public_x, sta_x)
    }

    /// `c` = the station's public x, `a` = the AP's, `peer` = the other
    /// side's.
    fn derive_ordered(
        &self,
        c: &[u8; 32],
        a: &[u8; 32],
        peer: &[u8; 32],
    ) -> Option<([u8; 32], [u8; 16])> {
        // Either y gives the same x for the shared point.
        let pt = Point::from_x(peer, 0)?;
        let z = mul(&self.secret, &pt)?.x();
        // salt = C | A | group (little endian, as hostapd and the 802.11
        // element encode it).
        let mut salt = [0u8; 66];
        salt[..32].copy_from_slice(c);
        salt[32..64].copy_from_slice(a);
        salt[64..].copy_from_slice(&GROUP.to_le_bytes());
        let prk = hkdf_extract(&salt, &[&z]);
        let mut pmk = [0u8; 32];
        hkdf_expand(&prk, b"OWE Key Generation", &mut pmk);
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(c);
        h.update(a);
        let d = h.finalize();
        let mut pmkid = [0u8; 16];
        pmkid.copy_from_slice(&d[..16]);
        Some((pmk, pmkid))
    }
}

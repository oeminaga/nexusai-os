//! Zero-trust client policy decision from the signed trust bundle (pure leaf).
//!
//! 2026-12-01: certsvc's NXCB bundle now carries the mTLS client policy
//! (grants, revocations, expiry). This leaf only DECIDES: it takes the
//! already-verified bundle layer, the operator's local restrictions and the
//! clock, and answers allow-with-scope or deny-with-reason. No kernel
//! globals, no I/O, core + alloc only, so it is host-mountable and testable
//! (UCF AC-006 / CR-008). The caller owns audit rows and persistence.
//!
//! Layering rule: the local layer can only NARROW the bundle (revoke, drop
//! scope bits); it can never add a grant. A bundle that is active also shuts
//! the local verbs that would widen or replace policy (`verb_allowed`).

#![forbid(unsafe_code)]

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

/// 2026-12-01: how long past `not_after` a stale bundle keeps working. A board
/// that lost its uplink for a week must not lock every clinician out, but the
/// window is bounded so a dead refresh path is eventually fail-closed.
pub const GRACE_S: u64 = 7 * 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientGrant {
    pub fp: [u8; 32],
    pub scope_mask: u64,
    pub client_id: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundlePolicy {
    // 2026-12-01: fields are private so `decide()`'s binary searches can only
    // ever see vectors sorted by `new`; an unsorted literal would fail open.
    clients: Vec<ClientGrant>,
    revoked_fp: Vec<[u8; 32]>,
    revoked_serials: Vec<Vec<u8>>,
    ca_issuer_hashes: Vec<[u8; 32]>,
    not_after: u64,
}

impl BundlePolicy {
    pub fn clients(&self) -> &[ClientGrant] {
        &self.clients
    }
    pub fn revoked_fp(&self) -> &[[u8; 32]] {
        &self.revoked_fp
    }
    pub fn revoked_serials(&self) -> &[Vec<u8>] {
        &self.revoked_serials
    }
    pub fn ca_issuer_hashes(&self) -> &[[u8; 32]] {
        &self.ca_issuer_hashes
    }
    pub fn not_after(&self) -> u64 {
        self.not_after
    }

    pub fn new(
        mut clients: Vec<ClientGrant>,
        mut revoked_fp: Vec<[u8; 32]>,
        revoked_serials: Vec<Vec<u8>>,
        ca_issuer_hashes: Vec<[u8; 32]>,
        not_after: u64,
    ) -> Self {
        // Stable sort + dedup by fp: the first listed grant for an fp wins,
        // so a duplicate can never silently widen scope after the sort.
        clients.sort_by(|a, b| a.fp.cmp(&b.fp));
        clients.dedup_by(|b, a| a.fp == b.fp);
        revoked_fp.sort_unstable();
        revoked_fp.dedup();
        Self {
            clients,
            revoked_fp,
            revoked_serials,
            ca_issuer_hashes,
            not_after,
        }
    }
}

/// Plain-data constructor so callers (and host tests) need no `nxcert_bundle`
/// types; same as [`BundlePolicy::new`] over any iterables.
pub fn policy_from(
    clients: impl IntoIterator<Item = ClientGrant>,
    revoked_fp: impl IntoIterator<Item = [u8; 32]>,
    revoked_serials: impl IntoIterator<Item = Vec<u8>>,
    ca_issuer_hashes: impl IntoIterator<Item = [u8; 32]>,
    not_after: u64,
) -> BundlePolicy {
    BundlePolicy::new(
        clients.into_iter().collect(),
        revoked_fp.into_iter().collect(),
        revoked_serials.into_iter().collect(),
        ca_issuer_hashes.into_iter().collect(),
        not_after,
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestrictError {
    Truncated,
    BadLine,
    BadHex,
}

/// Local, operator-written narrowing layer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Restrictions {
    // Private for the same reason as `BundlePolicy`: kept sorted by the mutators.
    revoked: Vec<[u8; 32]>,
    dropped: Vec<([u8; 32], u64)>,
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_fp(s: &str) -> Result<[u8; 32], RestrictError> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return Err(RestrictError::BadHex);
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        let h = hex_nibble(b[2 * i]).ok_or(RestrictError::BadHex)?;
        let l = hex_nibble(b[2 * i + 1]).ok_or(RestrictError::BadHex)?;
        *o = (h << 4) | l;
    }
    Ok(out)
}

fn push_hex(s: &mut String, bytes: &[u8]) {
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
}

impl Restrictions {
    pub fn revoked(&self) -> &[[u8; 32]] {
        &self.revoked
    }
    pub fn dropped(&self) -> &[([u8; 32], u64)] {
        &self.dropped
    }

    /// Parse the saved file. 2026-12-01: `end` is mandatory and must be last,
    /// so a write cut short by power loss is rejected rather than read as a
    /// shorter (more permissive) restriction set.
    pub fn parse(text: &str) -> Result<Self, RestrictError> {
        let mut r = Restrictions::default();
        let mut ended = false;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if ended {
                return Err(RestrictError::BadLine);
            }
            let mut it = line.split_whitespace();
            match it.next() {
                Some("end") => {
                    if it.next().is_some() {
                        return Err(RestrictError::BadLine);
                    }
                    ended = true;
                }
                Some("rev") => {
                    let fp = parse_fp(it.next().ok_or(RestrictError::BadLine)?)?;
                    if it.next().is_some() {
                        return Err(RestrictError::BadLine);
                    }
                    r.revoke(fp);
                }
                Some("drop") => {
                    let fp = parse_fp(it.next().ok_or(RestrictError::BadLine)?)?;
                    let m = it.next().ok_or(RestrictError::BadLine)?;
                    // from_str_radix accepts a leading '+'; the file format does not.
                    if m.is_empty() || !m.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err(RestrictError::BadHex);
                    }
                    let mask = u64::from_str_radix(m, 16).map_err(|_| RestrictError::BadHex)?;
                    if it.next().is_some() {
                        return Err(RestrictError::BadLine);
                    }
                    r.drop_scope(fp, mask);
                }
                _ => return Err(RestrictError::BadLine),
            }
        }
        if ended {
            Ok(r)
        } else {
            Err(RestrictError::Truncated)
        }
    }

    pub fn render(&self) -> String {
        let mut s = String::new();
        for fp in &self.revoked {
            s.push_str("rev ");
            push_hex(&mut s, fp);
            s.push('\n');
        }
        for (fp, m) in &self.dropped {
            s.push_str("drop ");
            push_hex(&mut s, fp);
            let _ = writeln!(s, " {m:x}");
        }
        s.push_str("end\n");
        s
    }

    pub fn revoke(&mut self, fp: [u8; 32]) {
        if let Err(i) = self.revoked.binary_search(&fp) {
            self.revoked.insert(i, fp);
        }
    }

    /// Drop scope bits for `fp`; repeated drops accumulate (OR).
    pub fn drop_scope(&mut self, fp: [u8; 32], mask: u64) {
        match self.dropped.binary_search_by(|e| e.0.cmp(&fp)) {
            Ok(i) => self.dropped[i].1 |= mask,
            Err(i) => self.dropped.insert(i, (fp, mask)),
        }
    }

    /// Remove every local restriction on `fp`; true when something was lifted.
    pub fn lift(&mut self, fp: [u8; 32]) -> bool {
        let n = self.revoked.len() + self.dropped.len();
        self.revoked.retain(|f| *f != fp);
        self.dropped.retain(|e| e.0 != fp);
        n != self.revoked.len() + self.dropped.len()
    }
}

pub struct Presented<'a> {
    pub fp: &'a [u8; 32],
    pub serial: &'a [u8],
    pub issuer_hash: &'a [u8; 32],
    /// Leaf `(notBefore, notAfter)` (Unix seconds) when the caller has the
    /// certificate (handshake, live sweep); `None` for fp-only lookups.
    /// 2026-12-01 fix round 1: certsvc drops an expired client from the next
    /// bundle, but until that bundle arrives the board itself refuses a
    /// leaf outside its validity (only when the clock is set).
    pub validity: Option<(u64, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grace {
    Valid,
    InGrace { remaining_s: u64 },
    Over,
}

/// `now == None` = clock not set. 2026-12-01: an unset clock must never be
/// the reason a client is locked out (RTC-less boards boot at epoch 0 until
/// NTP), so it reads as `Valid`; the bundle's signature chain already bounds it.
pub fn grace(not_after: u64, now: Option<u64>) -> Grace {
    let Some(now) = now else {
        return Grace::Valid;
    };
    if now <= not_after {
        return Grace::Valid;
    }
    let late = now - not_after;
    if late < GRACE_S {
        Grace::InGrace {
            remaining_s: GRACE_S - late,
        }
    } else {
        Grace::Over
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DenyReason {
    NotGranted,
    BundleRevoked,
    SerialRevoked,
    LocallyRevoked,
    GraceOver,
    /// 2026-12-01 fix round 1: the local restrictions file could not be read
    /// or parsed; every identity is refused until it is repaired or reset,
    /// so operator revocations never lapse silently.
    RestrictionsUnreadable,
    /// 2026-12-01 fix round 1: a v2 bundle was accepted once (stored
    /// `min_version` V2) but no valid bundle is installed now; the legacy pins
    /// must not take over again, so every client is refused.
    NoValidBundle,
    /// 2026-12-01 fix round 1: the granted leaf is outside its
    /// notBefore..notAfter while the wall clock is set.
    CertExpired,
}

impl DenyReason {
    pub fn label(self) -> &'static str {
        match self {
            DenyReason::NotGranted => "not-granted",
            DenyReason::BundleRevoked => "bundle-revoked",
            DenyReason::SerialRevoked => "serial-revoked",
            DenyReason::LocallyRevoked => "locally-revoked",
            DenyReason::GraceOver => "grace-over",
            DenyReason::RestrictionsUnreadable => "restrictions-unreadable",
            DenyReason::NoValidBundle => "no-valid-bundle",
            DenyReason::CertExpired => "cert-expired",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow { scope: u64, client_id: u32 },
    Deny(DenyReason),
}

/// Serials compare as canonical big-endian: DER INTEGER may carry a leading
/// 0x00 to keep the value positive, issuers differ on emitting it.
fn canon(s: &[u8]) -> &[u8] {
    let n = s.iter().take_while(|b| **b == 0).count();
    &s[n..]
}

pub fn decide(p: &BundlePolicy, r: &Restrictions, c: &Presented, now: Option<u64>) -> Decision {
    if r.revoked.binary_search(c.fp).is_ok() {
        return Decision::Deny(DenyReason::LocallyRevoked);
    }
    if p.revoked_fp.binary_search(c.fp).is_ok() {
        return Decision::Deny(DenyReason::BundleRevoked);
    }
    // A serial is only unique per issuer: honour a revoked serial only when
    // the presenting chain's issuer is one the bundle itself lists.
    if p.ca_issuer_hashes.contains(c.issuer_hash) {
        let s = canon(c.serial);
        if p.revoked_serials.iter().any(|x| canon(x) == s) {
            return Decision::Deny(DenyReason::SerialRevoked);
        }
    }
    let Ok(i) = p.clients.binary_search_by(|g| g.fp.cmp(c.fp)) else {
        return Decision::Deny(DenyReason::NotGranted);
    };
    if let (Some((not_before, not_after)), Some(now)) = (c.validity, now) {
        if now < not_before || now > not_after {
            return Decision::Deny(DenyReason::CertExpired);
        }
    }
    if grace(p.not_after, now) == Grace::Over {
        return Decision::Deny(DenyReason::GraceOver);
    }
    let g = &p.clients[i];
    let dropped = r
        .dropped
        .binary_search_by(|e| e.0.cmp(c.fp))
        .map_or(0, |j| r.dropped[j].1);
    Decision::Allow {
        scope: g.scope_mask & !dropped,
        client_id: g.client_id,
    }
}

/// While a bundle is active only read and narrowing verbs stay open; anything
/// that could grant or replace policy locally is closed.
pub fn verb_allowed(verb: &str, bundle_active: bool) -> bool {
    if !bundle_active {
        return true;
    }
    matches!(
        verb,
        "status"
            | "list"
            | "rev-list"
            | "scope-list"
            | "rev-add"
            | "scope-drop"
            | "unrestrict"
            | "restrict-reset"
    )
}

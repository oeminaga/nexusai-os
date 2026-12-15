//! NXCB0001 wire format: constants, field structs and the refusal vocabulary.
//!
//! All integers are little-endian.  The layouts below are the protocol; the
//! parser in `parse.rs` and the encoder in `encode.rs` are two views of the
//! same bytes, and the host tests pin them against each other.
//!
//! File:
//! ```text
//! b"NXCB0001" | u32 len(signer) | signer | u32 len(body) | body
//!           | ed25519_sig[64] | mldsa65_sig[3309]
//! ```
//! Signer (fixed [`SIGNER_LEN`] bytes):
//! `key_id u32 | not_before u64 | not_after u64 | revokes_below u32 |
//!  ed25519_pk[32] | mldsa65_pk[1952] | root_ed25519_sig[64] |
//!  root_mldsa65_sig[3309]`, where the root signs
//! `b"NXCB-SIGNER-v1" | <the fields before the signatures>`.
//! Body:
//! `tenant[16] | group[16] | seq u64 | issued_at u64 | not_after u64 |
//!  ca: u16 n, n x (u16 len, der) |
//!  recipients: u8 n, n x (u8 kind {1 workstation, 2 recovery}, u8 name_len,
//!              name, u16 len, der) |
//!  revoked: u16 n, n x (u8 len, serial) |
//!  identities: u16 n, n x (u8 len, board_serial ascii, u16 len, der)`.
//! The bundle signature message is `b"NXCB-BUNDLE-v1" | key_id u32 | body`.
//!
//! NXCB0002 (2026-12-01, zero-trust client policy from the trust bundle):
//! identical file, signer and body prefix, magic `b"NXCB0002"`, bundle domain
//! `b"NXCB-BUNDLE-v2"` (the signer domain stays `-v1`: the signer cert layout
//! did not change), and the body gains two sections APPENDED after the
//! identities:
//! `clients: u16 n, n x (fp[32] | scope_mask u64 | client_id u32) |
//!  revoked_fp: u16 n, n x fp[32]`.
//! A v1 body carries neither section, so a v1 file can never smuggle client
//! policy and a v2 signature can never be replayed as v1 (distinct domains).

/// File magic, version 1.
pub const MAGIC: &[u8; 8] = b"NXCB0001";
/// File magic, version 2 (client policy sections).
pub const MAGIC_V2: &[u8; 8] = b"NXCB0002";
/// Domain separation for the root signature over a signer certificate.
pub const SIGNER_DOMAIN: &[u8] = b"NXCB-SIGNER-v1";
/// Domain separation for the signer signature over a bundle body.
pub const BUNDLE_DOMAIN: &[u8] = b"NXCB-BUNDLE-v1";
/// Bundle-signature domain for version 2.  Distinct from v1 so a signature
/// over a v2 body can never verify as a v1 body or the reverse (downgrade).
pub const BUNDLE_DOMAIN_V2: &[u8] = b"NXCB-BUNDLE-v2";

/// Whole-file cap: 512 KiB.  Raised from 256 KiB on 2026-12-01: v2 adds up to
/// 1024 x 44 B clients + 4096 x 32 B revoked fingerprints (~172 KiB) on top of
/// the v1 content.  Checked before any other parsing so a hostile size never
/// reaches the cursor.  `verify` keeps a stack scratch of this size.
pub const MAX_FILE: usize = 524_288;
/// At most 1024 client entries in a v2 bundle.
pub const MAX_CLIENTS: usize = 1024;
/// At most 4096 revoked client fingerprints in a v2 bundle.
pub const MAX_REVOKED_FP: usize = 4096;
/// One certificate DER (CA, recipient or identity) at most 8 KiB.
pub const MAX_CERT: usize = 8192;
/// At most 16 recipients per group bundle (15 workstation + 1 recovery).
pub const MAX_RECIPIENTS: usize = 16;
/// Recipient name / board serial: 1..=32 bytes, no control characters.
pub const MAX_NAME: usize = 32;
/// Revoked certificate serial: at most 20 bytes (RFC 5280 upper bound).
pub const MAX_SERIAL: usize = 20;
/// A bundle `issued_at` this far ahead of the board clock is refused
/// (`IssuedInFuture`); below it the issued-at raises the clock floor.
pub const FUTURE_SLACK_S: u64 = 86_400;

pub const ED25519_PK_LEN: usize = 32;
pub const ED25519_SIG_LEN: usize = 64;
pub const MLDSA65_PK_LEN: usize = 1952;
pub const MLDSA65_SIG_LEN: usize = 3309;

/// Signer bytes covered by the root signature.
pub const SIGNER_FIELDS_LEN: usize = 4 + 8 + 8 + 4 + ED25519_PK_LEN + MLDSA65_PK_LEN;
/// Whole signer certificate section (fields + both root signatures).
pub const SIGNER_LEN: usize = SIGNER_FIELDS_LEN + ED25519_SIG_LEN + MLDSA65_SIG_LEN;

/// Bundle format version, selected by the file magic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Version {
    /// `NXCB0001`: no client policy sections.
    V1,
    /// `NXCB0002`: appends `clients` and `revoked_fp`.
    V2,
}

impl Version {
    /// File magic for this version.
    pub fn magic(self) -> &'static [u8; 8] {
        match self {
            Version::V1 => MAGIC,
            Version::V2 => MAGIC_V2,
        }
    }

    /// Bundle-signature domain for this version.
    pub fn bundle_domain(self) -> &'static [u8] {
        match self {
            Version::V1 => BUNDLE_DOMAIN,
            Version::V2 => BUNDLE_DOMAIN_V2,
        }
    }
}

/// One zero-trust client entry (v2): the SHA-256 fingerprint of the client
/// certificate, the u64 scope namespace (session bits 0-8, FHIR bits 16+) and
/// the certsvc record id (no names on the board).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientIn {
    pub fp: [u8; 32],
    pub scope_mask: u64,
    pub client_id: u32,
}

/// Recipient kind byte in the body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Hospital workstation / department machine.
    Workstation,
    /// Hospital offline recovery key; exactly one per bundle (the count is
    /// enforced by Task 2's verify, not by parse).
    Recovery,
}

impl Kind {
    /// Wire byte (`1` workstation, `2` recovery).
    pub fn to_byte(self) -> u8 {
        match self {
            Kind::Workstation => 1,
            Kind::Recovery => 2,
        }
    }

    /// Decode a wire byte; any other value is structurally malformed.
    pub fn from_byte(b: u8) -> Option<Kind> {
        match b {
            1 => Some(Kind::Workstation),
            2 => Some(Kind::Recovery),
            _ => None,
        }
    }
}

/// Signer certificate fields (everything before the root signatures).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignerFields {
    pub key_id: u32,
    pub not_before: u64,
    pub not_after: u64,
    /// Signer key ids below this are revoked from this bundle on.
    pub revokes_below: u32,
    pub ed25519_pk: [u8; ED25519_PK_LEN],
    pub mldsa65_pk: [u8; MLDSA65_PK_LEN],
}

/// One recipient entry as handed to the encoder.
#[derive(Clone, Copy, Debug)]
pub struct RecipientIn<'a> {
    pub kind: Kind,
    pub name: &'a str,
    pub der: &'a [u8],
}

/// Bundle body as handed to the encoder.
#[derive(Clone, Debug)]
pub struct BodyFields<'a> {
    /// Selects the layout; `clients` / `revoked_fp` must be empty for V1.
    pub version: Version,
    pub tenant: [u8; 16],
    pub group: [u8; 16],
    /// Strictly increasing per tenant+group; the board refuses `seq <=` the
    /// stored one (`Rollback`).
    pub seq: u64,
    pub issued_at: u64,
    pub not_after: u64,
    /// Issuing-CA certificate DERs (for the board's mTLS listeners).
    pub ca: &'a [&'a [u8]],
    pub recipients: &'a [RecipientIn<'a>],
    /// Revoked certificate serials.
    pub revoked: &'a [&'a [u8]],
    /// Renewed board identity certificates keyed by board serial (ascii).
    pub identities: &'a [(&'a str, &'a [u8])],
    /// v2 only: client policy entries, fingerprints unique.
    pub clients: &'a [ClientIn],
    /// v2 only: revoked client fingerprints; none may also be in `clients`.
    pub revoked_fp: &'a [[u8; 32]],
}

/// Every way a bundle file, body or call can be refused.  `label()` is the
/// stable, greppable form (console refusal lines, audit rows, QEMU scenario).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// File larger than [`MAX_FILE`]; checked first, before magic.
    TooLarge,
    /// Magic mismatch.
    BadMagic,
    /// Fewer bytes than a length field or a fixed section requires.
    Truncated,
    /// Any other structural inconsistency (wrong fixed length, bad kind
    /// byte, trailing bytes, oversized serial).
    Malformed,
    /// A root signature over the signer certificate did not verify.
    SignerSig,
    /// Clock set and outside the signer certificate's validity window.
    SignerExpired,
    /// Signer key id below the stored `revokes_below` floor.
    SignerRevoked,
    /// A signer signature over the bundle did not verify.
    BundleSig,
    /// Bundle tenant id is not the provisioned one.
    WrongTenant,
    /// Bundle group id is not the provisioned one.
    WrongGroup,
    /// `seq <=` the stored sequence.
    Rollback,
    /// Clock set and `now >= not_after`.
    Expired,
    /// Clock set and `issued_at > now + FUTURE_SLACK_S`.
    IssuedInFuture,
    /// Not exactly one recovery recipient (Task 2 verify).
    RecoveryCount,
    /// More than [`MAX_RECIPIENTS`] recipients.
    TooManyRecipients,
    /// Recipient name appears twice in one bundle.
    DuplicateName,
    /// Name / board serial empty, over [`MAX_NAME`] or with a control
    /// character (board serials must additionally be printable ascii).
    BadName,
    /// A certificate DER exceeds [`MAX_CERT`].
    CertTooLarge,
    // Append-only below (2026-12-01, v2): labels are wire protocol.
    /// More than [`MAX_CLIENTS`] client entries.
    TooManyClients,
    /// Two client entries with the same fingerprint.
    DuplicateClient,
    /// A fingerprint is both a client and in the revoked list.
    ClientRevokedConflict,
    /// Reserved for verify/install: a v1 bundle offered after a v2 one.
    VersionDowngrade,
}

impl Refusal {
    /// Stable kebab-case label — wire protocol for console lines and audit
    /// rows (the QEMU scenario greps `rollback`, `wrong-group`, `bundle-sig`).
    pub fn label(self) -> &'static str {
        match self {
            Refusal::TooLarge => "too-large",
            Refusal::BadMagic => "bad-magic",
            Refusal::Truncated => "truncated",
            Refusal::Malformed => "malformed",
            Refusal::SignerSig => "signer-sig",
            Refusal::SignerExpired => "signer-expired",
            Refusal::SignerRevoked => "signer-revoked",
            Refusal::BundleSig => "bundle-sig",
            Refusal::WrongTenant => "wrong-tenant",
            Refusal::WrongGroup => "wrong-group",
            Refusal::Rollback => "rollback",
            Refusal::Expired => "expired",
            Refusal::IssuedInFuture => "issued-in-future",
            Refusal::RecoveryCount => "recovery-count",
            Refusal::TooManyRecipients => "too-many-recipients",
            Refusal::DuplicateName => "duplicate-name",
            Refusal::BadName => "bad-name",
            Refusal::CertTooLarge => "cert-too-large",
            Refusal::TooManyClients => "too-many-clients",
            Refusal::DuplicateClient => "duplicate-client",
            Refusal::ClientRevokedConflict => "client-revoked-conflict",
            Refusal::VersionDowngrade => "version-downgrade",
        }
    }
}

/// Recipient name rule, shared by encoder and parser so both refuse exactly
/// the same names: 1..=[`MAX_NAME`] bytes of UTF-8 without control
/// characters (plan Global Constraints; a name is echoed on the console, so
/// control characters are a terminal-injection vector).
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME && !name.chars().any(char::is_control)
}

/// Board serial rule for the identity list: printable ascii only, same
/// length window as a name.  (`u8 len` bounds the wire at 255; the tighter
/// cap keeps `cert status` lines bounded.)
pub(crate) fn valid_board_serial(serial: &str) -> bool {
    !serial.is_empty()
        && serial.len() <= MAX_NAME
        && serial.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

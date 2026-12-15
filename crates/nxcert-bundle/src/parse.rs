//! Zero-copy structural parser for NXCB0001.
//!
//! Parsing authenticates nothing: Task 2 verifies the root and bundle
//! signatures after this pass.  Every read is bounds-checked and every list is
//! validated before its slice is exposed through an iterator, so malformed
//! input cannot make an iterator panic or read outside the file.

use core::str;

use crate::format::{
    valid_board_serial, valid_name, ClientIn, Kind, Refusal, SignerFields, Version, MAGIC,
    MAGIC_V2, MAX_CERT, MAX_CLIENTS, MAX_FILE, MAX_RECIPIENTS, MAX_REVOKED_FP, MAX_SERIAL,
    SIGNER_LEN,
};

/// A parsed file borrowing every variable-length field from the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parsed<'a> {
    /// Selected by the file magic; also selects the signature domain.
    pub version: Version,
    pub signer: Signer<'a>,
    pub body: Body<'a>,
    pub body_bytes: &'a [u8],
    pub ed_sig: &'a [u8; 64],
    pub ml_sig: &'a [u8; 3309],
}

/// Signer certificate fields and its two root signatures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Signer<'a> {
    pub key_id: u32,
    pub not_before: u64,
    pub not_after: u64,
    pub revokes_below: u32,
    pub ed25519_pk: &'a [u8; 32],
    pub mldsa65_pk: &'a [u8; 1952],
    pub root_ed25519_sig: &'a [u8; 64],
    pub root_mldsa65_sig: &'a [u8; 3309],
}

impl Signer<'_> {
    /// Copy the signer fields into the encoder/verifier representation.
    pub fn fields(&self) -> SignerFields {
        SignerFields {
            key_id: self.key_id,
            not_before: self.not_before,
            not_after: self.not_after,
            revokes_below: self.revokes_below,
            ed25519_pk: *self.ed25519_pk,
            mldsa65_pk: *self.mldsa65_pk,
        }
    }
}

/// One export recipient borrowed from the body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recipient<'a> {
    pub kind: Kind,
    pub name: &'a str,
    pub der: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct List<'a> {
    bytes: &'a [u8],
    count: usize,
}

/// Fixed body fields plus validated slices for its four variable-length lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Body<'a> {
    pub version: Version,
    pub tenant: &'a [u8; 16],
    pub group: &'a [u8; 16],
    pub seq: u64,
    pub issued_at: u64,
    pub not_after: u64,
    ca: List<'a>,
    recipients: List<'a>,
    revoked: List<'a>,
    identities: List<'a>,
    /// v2 sections; empty (count 0) for v1.  Fixed-width entries, so the
    /// iterators are plain chunk walks over bytes validated at parse time.
    clients: List<'a>,
    revoked_fp: List<'a>,
}

/// Wire size of one client entry: fp[32] | scope_mask u64 | client_id u32.
const CLIENT_LEN: usize = 32 + 8 + 4;

impl<'a> Body<'a> {
    /// v2 client policy entries (always empty for v1), in wire order.
    pub fn clients(&self) -> impl Iterator<Item = ClientIn> + Clone + 'a {
        self.clients
            .bytes
            .chunks_exact(CLIENT_LEN)
            .filter_map(read_client)
    }

    /// v2 revoked client fingerprints (always empty for v1), in wire order.
    pub fn revoked_fp(&self) -> impl Iterator<Item = &'a [u8; 32]> + Clone {
        self.revoked_fp
            .bytes
            .chunks_exact(32)
            .filter_map(|c| <&[u8; 32]>::try_from(c).ok())
    }

    pub fn ca(&self) -> impl Iterator<Item = &'a [u8]> + Clone {
        CertIter::new(self.ca)
    }

    pub fn recipients(&self) -> impl Iterator<Item = Recipient<'a>> + Clone {
        RecipientIter::new(self.recipients)
    }

    pub fn revoked(&self) -> impl Iterator<Item = &'a [u8]> + Clone {
        RevokedIter::new(self.revoked)
    }

    pub fn identities(&self) -> impl Iterator<Item = (&'a str, &'a [u8])> + Clone {
        IdentityIter::new(self.identities)
    }
}

#[derive(Clone, Copy)]
struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], Refusal> {
        let end = self.pos.checked_add(len).ok_or(Refusal::Truncated)?;
        let taken = self.bytes.get(self.pos..end).ok_or(Refusal::Truncated)?;
        self.pos = end;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Result<&'a [u8; N], Refusal> {
        self.take(N)?.try_into().map_err(|_| Refusal::Truncated)
    }

    fn u8(&mut self) -> Result<u8, Refusal> {
        Ok(*self.array::<1>()?.first().ok_or(Refusal::Truncated)?)
    }

    fn u16(&mut self) -> Result<u16, Refusal> {
        Ok(u16::from_le_bytes(*self.array::<2>()?))
    }

    fn u32(&mut self) -> Result<u32, Refusal> {
        Ok(u32::from_le_bytes(*self.array::<4>()?))
    }

    fn u64(&mut self) -> Result<u64, Refusal> {
        Ok(u64::from_le_bytes(*self.array::<8>()?))
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn slice_from(&self, start: usize) -> Result<&'a [u8], Refusal> {
        self.bytes.get(start..self.pos).ok_or(Refusal::Malformed)
    }
}

/// Parse the file structure without verifying either signature layer.
pub fn parse(file: &[u8]) -> Result<Parsed<'_>, Refusal> {
    if file.len() > MAX_FILE {
        return Err(Refusal::TooLarge);
    }

    let mut cursor = Cursor::new(file);
    let magic = cursor.take(MAGIC.len())?;
    let version = if magic == MAGIC {
        Version::V1
    } else if magic == MAGIC_V2 {
        Version::V2
    } else {
        return Err(Refusal::BadMagic);
    };

    let signer_len = usize::try_from(cursor.u32()?).map_err(|_| Refusal::TooLarge)?;
    if signer_len != SIGNER_LEN {
        return Err(Refusal::Malformed);
    }
    let signer = parse_signer(cursor.take(signer_len)?)?;

    let body_len = usize::try_from(cursor.u32()?).map_err(|_| Refusal::TooLarge)?;
    let body_bytes = cursor.take(body_len)?;
    let body = parse_body(version, body_bytes)?;

    let ed_sig = cursor.array::<64>()?;
    let ml_sig = cursor.array::<3309>()?;
    if cursor.remaining() != 0 {
        return Err(Refusal::Malformed);
    }

    Ok(Parsed {
        version,
        signer,
        body,
        body_bytes,
        ed_sig,
        ml_sig,
    })
}

fn parse_signer(bytes: &[u8]) -> Result<Signer<'_>, Refusal> {
    let mut cursor = Cursor::new(bytes);
    let signer = Signer {
        key_id: cursor.u32()?,
        not_before: cursor.u64()?,
        not_after: cursor.u64()?,
        revokes_below: cursor.u32()?,
        ed25519_pk: cursor.array::<32>()?,
        mldsa65_pk: cursor.array::<1952>()?,
        root_ed25519_sig: cursor.array::<64>()?,
        root_mldsa65_sig: cursor.array::<3309>()?,
    };
    if cursor.remaining() != 0 {
        return Err(Refusal::Malformed);
    }
    Ok(signer)
}

fn parse_body(version: Version, bytes: &[u8]) -> Result<Body<'_>, Refusal> {
    let mut cursor = Cursor::new(bytes);
    let tenant = cursor.array::<16>()?;
    let group = cursor.array::<16>()?;
    let seq = cursor.u64()?;
    let issued_at = cursor.u64()?;
    let not_after = cursor.u64()?;

    let ca_count = usize::from(cursor.u16()?);
    let ca_start = cursor.pos;
    for _ in 0..ca_count {
        read_cert(&mut cursor)?;
    }
    let ca = List {
        bytes: cursor.slice_from(ca_start)?,
        count: ca_count,
    };

    let recipient_count = usize::from(cursor.u8()?);
    if recipient_count > MAX_RECIPIENTS {
        return Err(Refusal::TooManyRecipients);
    }
    let recipients_start = cursor.pos;
    for _ in 0..recipient_count {
        read_recipient(&mut cursor)?;
    }
    let recipients = List {
        bytes: cursor.slice_from(recipients_start)?,
        count: recipient_count,
    };

    let revoked_count = usize::from(cursor.u16()?);
    let revoked_start = cursor.pos;
    for _ in 0..revoked_count {
        read_revoked(&mut cursor)?;
    }
    let revoked = List {
        bytes: cursor.slice_from(revoked_start)?,
        count: revoked_count,
    };

    let identity_count = usize::from(cursor.u16()?);
    let identities_start = cursor.pos;
    for _ in 0..identity_count {
        read_identity(&mut cursor)?;
    }
    let identities = List {
        bytes: cursor.slice_from(identities_start)?,
        count: identity_count,
    };
    // v1 ends here; v2 appends the client policy sections.  A v1 body with
    // trailing bytes stays Malformed, so policy cannot ride in a v1 file.
    let empty = List {
        bytes: &[],
        count: 0,
    };
    let (clients, revoked_fp) = if version == Version::V2 {
        let client_count = usize::from(cursor.u16()?);
        if client_count > MAX_CLIENTS {
            return Err(Refusal::TooManyClients);
        }
        let clients = List {
            bytes: cursor.take(client_count * CLIENT_LEN)?,
            count: client_count,
        };
        let fp_count = usize::from(cursor.u16()?);
        if fp_count > MAX_REVOKED_FP {
            return Err(Refusal::Malformed);
        }
        let revoked_fp = List {
            bytes: cursor.take(fp_count * 32)?,
            count: fp_count,
        };
        (clients, revoked_fp)
    } else {
        (empty, empty)
    };
    if cursor.remaining() != 0 {
        return Err(Refusal::Malformed);
    }

    // Bounded O(n^2) (n <= MAX_CLIENTS, MAX_REVOKED_FP), no scratch: a
    // duplicate client fingerprint, then any client also revoked.
    let all_clients = clients
        .bytes
        .chunks_exact(CLIENT_LEN)
        .filter_map(read_client);
    for (index, client) in all_clients.clone().enumerate() {
        if all_clients.clone().take(index).any(|p| p.fp == client.fp) {
            return Err(Refusal::DuplicateClient);
        }
    }
    for client in all_clients {
        if revoked_fp.bytes.chunks_exact(32).any(|r| r == client.fp) {
            return Err(Refusal::ClientRevokedConflict);
        }
    }

    let all_recipients = RecipientIter::new(recipients);
    for (index, recipient) in all_recipients.clone().enumerate() {
        if all_recipients
            .clone()
            .take(index)
            .any(|previous| previous.name == recipient.name)
        {
            return Err(Refusal::DuplicateName);
        }
    }

    Ok(Body {
        version,
        tenant,
        group,
        seq,
        issued_at,
        not_after,
        ca,
        recipients,
        revoked,
        identities,
        clients,
        revoked_fp,
    })
}

fn read_client(chunk: &[u8]) -> Option<ClientIn> {
    let fp: [u8; 32] = chunk.get(..32)?.try_into().ok()?;
    let scope_mask = u64::from_le_bytes(chunk.get(32..40)?.try_into().ok()?);
    let client_id = u32::from_le_bytes(chunk.get(40..44)?.try_into().ok()?);
    Some(ClientIn {
        fp,
        scope_mask,
        client_id,
    })
}

fn read_cert<'a>(cursor: &mut Cursor<'a>) -> Result<&'a [u8], Refusal> {
    let len = usize::from(cursor.u16()?);
    if len > MAX_CERT {
        return Err(Refusal::CertTooLarge);
    }
    cursor.take(len)
}

fn read_recipient<'a>(cursor: &mut Cursor<'a>) -> Result<Recipient<'a>, Refusal> {
    let kind = Kind::from_byte(cursor.u8()?).ok_or(Refusal::Malformed)?;
    let name_len = usize::from(cursor.u8()?);
    let name = str::from_utf8(cursor.take(name_len)?).map_err(|_| Refusal::BadName)?;
    if !valid_name(name) {
        return Err(Refusal::BadName);
    }
    let der = read_cert(cursor)?;
    Ok(Recipient { kind, name, der })
}

fn read_revoked<'a>(cursor: &mut Cursor<'a>) -> Result<&'a [u8], Refusal> {
    let len = usize::from(cursor.u8()?);
    if len > MAX_SERIAL {
        return Err(Refusal::Malformed);
    }
    cursor.take(len)
}

fn read_identity<'a>(cursor: &mut Cursor<'a>) -> Result<(&'a str, &'a [u8]), Refusal> {
    let serial_len = usize::from(cursor.u8()?);
    let serial = str::from_utf8(cursor.take(serial_len)?).map_err(|_| Refusal::BadName)?;
    if !valid_board_serial(serial) {
        return Err(Refusal::BadName);
    }
    let der = read_cert(cursor)?;
    Ok((serial, der))
}

#[derive(Clone)]
struct CertIter<'a> {
    cursor: Cursor<'a>,
    remaining: usize,
}

impl<'a> CertIter<'a> {
    fn new(list: List<'a>) -> Self {
        Self {
            cursor: Cursor::new(list.bytes),
            remaining: list.count,
        }
    }
}

impl<'a> Iterator for CertIter<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        match read_cert(&mut self.cursor) {
            Ok(der) => {
                self.remaining -= 1;
                Some(der)
            }
            Err(_) => {
                self.remaining = 0;
                None
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for CertIter<'_> {}

#[derive(Clone)]
struct RecipientIter<'a> {
    cursor: Cursor<'a>,
    remaining: usize,
}

impl<'a> RecipientIter<'a> {
    fn new(list: List<'a>) -> Self {
        Self {
            cursor: Cursor::new(list.bytes),
            remaining: list.count,
        }
    }
}

impl<'a> Iterator for RecipientIter<'a> {
    type Item = Recipient<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        match read_recipient(&mut self.cursor) {
            Ok(recipient) => {
                self.remaining -= 1;
                Some(recipient)
            }
            Err(_) => {
                self.remaining = 0;
                None
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for RecipientIter<'_> {}

#[derive(Clone)]
struct RevokedIter<'a> {
    cursor: Cursor<'a>,
    remaining: usize,
}

impl<'a> RevokedIter<'a> {
    fn new(list: List<'a>) -> Self {
        Self {
            cursor: Cursor::new(list.bytes),
            remaining: list.count,
        }
    }
}

impl<'a> Iterator for RevokedIter<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        match read_revoked(&mut self.cursor) {
            Ok(serial) => {
                self.remaining -= 1;
                Some(serial)
            }
            Err(_) => {
                self.remaining = 0;
                None
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for RevokedIter<'_> {}

#[derive(Clone)]
struct IdentityIter<'a> {
    cursor: Cursor<'a>,
    remaining: usize,
}

impl<'a> IdentityIter<'a> {
    fn new(list: List<'a>) -> Self {
        Self {
            cursor: Cursor::new(list.bytes),
            remaining: list.count,
        }
    }
}

impl<'a> Iterator for IdentityIter<'a> {
    type Item = (&'a str, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        match read_identity(&mut self.cursor) {
            Ok(identity) => {
                self.remaining -= 1;
                Some(identity)
            }
            Err(_) => {
                self.remaining = 0;
                None
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for IdentityIter<'_> {}

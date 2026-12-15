# USB export — certificate mode and automatic drive — design

Date: 2026-11-24. Status: draft for operator approval. Builds on
`2026-11-21-usb-readonly-drive-design.md` (the read-only USB drive) and
`2026-11-15-usb-mtp-recording-export-design.md` (export service, sessions,
audit).

## Intent

Board test 2026-11-24: the USB drive enumerated on a Mac, and the operator
then hit the two pain points of the encrypted mode — the `.zip` needs a
passphrase that is shown once on the board's screen, and every plug needs a
sign-in.  The operator asked for:

1. files encrypted to **certificates** instead of a passphrase, with one
   certificate per **department or workstation** (not per clinician);
2. a **backup plan**, because a certificate (its private key) can be lost;
3. the drive to appear **automatically** when a registered workstation is
   plugged in.

## Decisions taken with the operator (2026-11-24)

- Certificates, not passphrases; per department / workstation.
- A recovery path for lost keys is required.
- Automatic recognition on plug-in.
- Both RSA and P-256 certificates ("yes please" to "support both").

## Goals

- A third export mode, `cert`, next to `encrypted` (AE-2 zip) and `plain`.
- Each released file is one CMS file (`.p7m`) that any registered workstation
  opens with its private key, and the organisation recovery key always opens.
- Certificates are managed on the device by an Admin, audited.
- In `cert` mode the drive is presented on plug-in with no sign-in.
- Standard tooling opens the files: `openssl cms -decrypt` (OpenSSL 3.0+).

## Non-goals

- Authenticating the PC.  USB mass storage carries no host credential; the
  board cannot tell which computer is attached.  Access control moves to the
  content (only registered keys decrypt), see "Automatic drive".
- Certificate chain / CRL / OCSP validation.  Trust comes from an Admin
  registering a certificate and confirming its SHA-256 fingerprint.
- Mac recordings app support for `.p7m` (follow-up; v1 = OpenSSL CLI).
- Per-clinician certificates, smart cards on the board, `home` scope in cert
  mode (cert mode serves the `released` scope only).

## Anti-goals (failure even if it "works")

- A file only one key can open (no recovery recipient).
- Recording names, sha256 values or keys visible on a computer that holds no
  registered key.
- Any path that puts files on the drive without a human release:
  `rec export` keeps requiring a signed-in Admin or Clinician.
- A private key on the board.

## Constraints and current state

- `zip_aes` streams AE-2 entries with every size known up front and random
  access by CTR offset; the prepare phase computes the trailing MAC in one
  pass ("Preparing files NN%").  `exfat_view` needs every file size before the
  volume is built.  Cert mode must keep both properties.
- Crates already in the kernel: `p256` (ecdh), `rsa` 0.9 (public-key
  operations only here — RUSTSEC-2023-0071 concerns private-key timing),
  `aes-gcm`, `aes`, `sha2`, `hkdf`.  `x509_spki.rs` extracts P-256 / RSA
  SubjectPublicKeyInfo; it does not read validity or key usage.
- The board clock may be unset (no RTC battery, no network).  Expiry checks
  need it.
- Settings live in `/etc/agentic/usb_export.conf` (kernel-written).

## Approaches

1. **CMS AuthEnvelopedData (RFC 5083) with AES-256-GCM (RFC 5084)** —
   chosen.  GCM is CTR plus a GHASH tag, so random-access encryption and the
   one-pass prepare carry over from AE-2 unchanged; the tag authenticates the
   content.  OpenSSL 3.0+ decrypts it.  Cost: macOS's bundled LibreSSL does
   not; Mac users need Homebrew `openssl@3` (or the follow-up Mac app).
2. CMS EnvelopedData with AES-256-CBC — wider legacy support, but CBC
   encryption is sequential (no random-access READ without re-encrypting from
   the start) and unauthenticated.  Rejected.
3. `age` files — simplest crypto, but no X.509, so the hospital PKI does not
   fit.  Rejected by the operator's certificate requirement.

## Design

### Components

- `cms_env.rs` (pure leaf, host-tested): DER encoder for one
  `ContentInfo { AuthEnvelopedData }` with N recipients; exact total length
  from `(plaintext_len, recipients)`; header bytes; GCM keystream at any
  offset; GHASH tag state fed in order.  No FS, no RNG.
- Recipient types:
  - RSA certificate: `KeyTransRecipientInfo`, RSAES-OAEP SHA-256 (RFC 8017,
    RFC 4055), issuerAndSerialNumber.  Modulus 2048–4096 bits.
  - P-256 certificate: `KeyAgreeRecipientInfo`, ephemeral-static ECDH with
    `dhSinglePass-stdDH-sha256kdf-scheme` (RFC 5753) and `id-aes256-wrap`
    (RFC 3394).
- `x509_cert_info.rs` (pure leaf): from a DER/PEM certificate return
  issuer + serial (DER), notBefore/notAfter, keyUsage, SPKI (via
  `x509_spki`), SHA-256 fingerprint.  8 KiB cap, DER only.
- `usb_export` glue: per file a random 32-byte content key and 12-byte IV,
  wrapped once per recipient at prepare time; content keys live in RAM for
  the session only (zeroized at session end) — same lifetime as the AE-2 keys.

### Certificates on the device

- Store: `/etc/agentic/usb_export_certs.conf` (kernel-written, PEMs + names).
- `usb export cert add <name> <pem-path> [--recovery] --by <admin> <pw> <code>`
  prints subject, expiry and SHA-256 fingerprint; the Admin compares the
  fingerprint with IT's before relying on it.
- `usb export cert list` (read-only), `usb export cert remove <name> --by …`.
- Limits: at most 8 certificates in total, exactly one `--recovery`.
- Refused: expired or not-yet-valid (when the clock is set), keyUsage present
  without keyEncipherment (RSA) / keyAgreement (EC), unsupported key, > 8 KiB.
- Every change is a `CONFIG_CHANGE` audit row (SOC 2 CC8.1).

### Mode `cert`

- `usb export mode cert --by <admin> …` is refused unless one recovery and at
  least one workstation certificate are registered, and the clock is set.
- Each released file is encrypted to ALL registered certificates (one file,
  any registered workstation opens it).
- At export-session start, certificates are re-checked for expiry; an expired
  one is skipped with a status note, and the session is refused if the
  recovery certificate or every workstation certificate is unusable.

### Automatic drive (cert mode only)

- With sharing enabled and mode `cert`, plugging a PC in starts a session at
  once: no sign-in window; the board shows "Sharing encrypted files
  (certificate mode)".
- Names on the drive are neutral: `NX-0001.p7m`, `NX-0002.p7m`, … plus
  `INDEX.p7m` — an encrypted CSV (`file,recording,size,sha256,released_by,
  released_at`) to the same recipients.  Without a registered key a PC sees
  only neutral names and sizes.
- Session limits stay (10 min idle, 60 min total, unplug ends it); audit rows
  record `actor=auto(cert)` and the recipients' fingerprints.
- `encrypted` and `plain` modes keep the sign-in exactly as today.

### Lost certificate (the backup plan)

1. The recovery certificate is a recipient of every file and of the index;
   its private key is kept offline by the site (safe / HSM / split custody).
2. The originals stay on the board: after a key is lost, IT registers a new
   workstation certificate and the file is simply copied again.
3. HANDBOOK gets the recovery procedure; the board never holds a private key.

### Testing

- Host: `tests/cms_env_tests.rs` — lengths, header golden, random-access
  keystream equals sequential, tag over chunked feeds; recipient encodings;
  `x509_cert_info` against certificates generated by OpenSSL fixtures.
- Host fixture check: `tools/cms_check.py` decrypts generated `.p7m` with
  `openssl cms -decrypt` for an RSA and a P-256 recipient, and with the
  recovery key.
- QEMU: `make test-usb-cert` — cert add/list/refusals, mode cert refusals,
  automatic session on the loopback, neutral names, index decrypts, every
  file decrypts with each key (host OpenSSL 3), audit rows.
- Board: a G5 checklist (Mac + Windows + Linux decrypt, lost-key drill with
  the recovery key).

## Calls made while writing

- GCM over CBC (random access + authentication) — costs macOS LibreSSL.
- Neutral names + encrypted index in automatic mode — costs readable names
  in Finder; real names come from `INDEX.p7m`.
- One file for all registered certificates, not per-workstation selection.
- Mac app support deferred.

## Left to the builder

- DER length helpers, exact OID byte strings, CSV escaping in the index.
- Where `cms_env` and `zip_aes` share the GHASH/CTR seek code.

## Open question for the operator

- None blocking.  The site must supply the recovery certificate and its
  offline key handling.

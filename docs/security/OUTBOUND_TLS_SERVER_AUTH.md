# Outbound TLS: how the device authenticates a server

Status: implemented 2026-12-06 (P-384, RSA-PSS, name constraints and
strict-by-default the same day; operator revocation list 2026-12-12),
host-tested (`tests/x509_chain_tests.rs`) and, since 2026-12-12, run in QEMU
against a host OpenSSL server (`make test-tls-client-pqc`: an ML-DSA-65 chain
accepted through a CA anchor alone, the same chain refused under another host
name, and a pinned leaf and a valid chain each refused once revoked).
Not yet exercised on a board, and not externally audited.

The device carries no CA bundle. For every remote host the operator chooses
one of two ways to vouch for it. Both are set per host.

| | Leaf pin | CA trust anchor |
|---|---|---|
| Console | `server-pin add <host> <hex>` | `server-pin add-ca <host> <hex>` |
| Pin file kind | `1` | `3` |
| Hash of | the server's own certificate (DER) | an issuing-CA certificate the server sends (DER) |
| Check at handshake | the leaf equals the pinned certificate | full chain validation up to the anchor |
| Certificate renewal | needs a new pin | no change while the CA stays the same |

`server-pin remove <host>` removes leaf pins, `server-pin remove-ca <host>`
removes anchors, `server-pin status` counts both. Every change is audited
(`server_pin_install[_ca]`, `server_pin_revoke[_ca]`). The signed pin file is
`/etc/agentic/server-pins.conf` (HANDBOOK §7.4).

An entry typed at the local console is also written to
`/etc/agentic/server-pins.saved`, which only the kernel writes, and is in
force again after a restart. The reply says when an entry is not kept: a pin
or anchor added over SSH, any line of the agent, or an image whose filesystem
key changes at every boot. `remove`, `remove-ca` and `unrevoke-cert` take the
saved entry away too; an entry baked into the image comes back at the next
boot. Pin changes made from Python last until the restart.
If the saved list cannot be restored whole, a revocation may be missing: the
device then refuses every outbound TLS connection until `server-pin
reset-saved` at the local console deletes the list. The same holds while the
storage volume does not mount; `reset-saved` cannot end that, only a volume
that mounts (a restart, or `format fs CONFIRM` and a restart, which erases it).

## Baking servers into an image

To have servers trusted from the first boot, make them part of the image:

```
make flash SERVER_ANCHORS="api.example.org" SERVER_PINS="10.0.0.5=<64 hex>"
```

- `SERVER_ANCHORS` records the CA certificate the server sends (chain
  validated on the device; survives certificate renewal).
- `SERVER_PINS` records the server's own certificate.
- An entry is `host[:port]` (fetched at build time, port 443 by default, and
  verified against the build machine's CA store first) or `host=<sha256
  hex>` (no network; the only way for a server the build machine cannot
  verify).
- The build prints every host and hash it bakes and stops if a host cannot
  be resolved. The kernel prints `server-pins: baked installed=N failed=M`
  at boot (QEMU-verified 2026-12-06; board-unverified).

The entries live in the kernel image, so they have the image's own
integrity (verified boot) and need no separate signature. A baked entry can
only add trust for a host; a `strict` directive is not accepted there.
Tool: `tools/bake_server_pins.py`; set `NEXUSAI_SERVER_PINS_FILE` to bake a
hand-written file of `<host> <1|3> <hex>` lines instead.

## Getting the hashes

```
# everything the server sends, leaf first
openssl s_client -connect <host>:443 -showcerts </dev/null

# hash of one certificate saved as cert.pem
openssl x509 -in cert.pem -outform DER | shasum -a 256
```

The anchor must be a certificate that is in that list: normally the
intermediate that issued the leaf, or the root when the server sends it.

## What chain validation checks

Code: `src/kernel/x509_chain.rs` (pure, no kernel state).

- The leaf is inside its validity window and names the host in
  `subjectAltName` (DNS name, one-label wildcard, or IPv4 address). The
  subject common name is never used.
- The leaf's key usage and extended key usage, when present, allow a TLS
  server.
- Every issuer on the path to the anchor is a CA, may sign certificates, is
  inside its validity window, respects every path-length limit, and its key
  verifies the signature of the certificate below it.
- Name constraints of every issuer on the path hold for every certificate
  beneath it: permitted and excluded DNS-name and IP-address subtrees are
  enforced against `subjectAltName`.
- Certificates may arrive in any order; unrelated ones are ignored. At most
  8 certificates and 16 signature checks per handshake.

## Precedence

1. If the host has leaf pins, they decide alone. A valid chain never rescues
   a pin mismatch.
2. Otherwise, if the host has an anchor, the chain must validate. A failed
   chain is fatal in strict **and** permissive mode.
3. Otherwise the host is unknown and is refused.

Strict mode is the boot default in every compliance mode (since 2026-12-06;
before that a boot with HIPAA mode off started permissive). The only way to
talk to an unconfigured host is an explicit operator act for the current
boot: `server-pin strict off` (audited as `server_pin_strict_mode`), or a
`strict off` line in the signed pin file. Both are refused while HIPAA mode
is on. In that permissive mode an unknown host is accepted with **no**
server authentication, and the security log says so.

The security log records `server-chain-valid` or `server-chain-invalid` with
one reason code:

`chain-empty`, `chain-too-long`, `leaf-malformed`,
`unsupported-critical-extension`, `name-constraints-unsupported`,
`name-constraint-violation`,
`host-mismatch`, `not-yet-valid`, `expired`, `leaf-usage`, `issuer-not-ca`,
`path-length`, `unsupported-algorithm`, `classical-signature-refused`,
`bad-signature`, `signature-budget`, `no-trust-anchor`, `no-trusted-time`.

## Limits

- **Clock.** Validity dates need the wall clock. With no time set the chain
  is refused (`no-trusted-time`). The time used is whatever the kernel's
  time policy accepted (`time_policy.rs`, UCF TIME-001): an RTC value at
  boot, an operator-set time (audited), or NTP. NTP is unauthenticated (no
  NTS), so the policy compensates: two servers must agree when two or more
  are configured, a lone answer may move a set clock by at most one day,
  and no source may set a time below the floor. The floor starts at the
  build date and follows accepted time (one day behind it), saved in
  `/var/lib/time.floor`.
  What is left: someone who controls the device's time sources can hold the
  clock back as far as the floor and so keep a certificate that expired
  after that point acceptable. On images with a per-boot filesystem key the
  saved floor does not survive a reboot, so there the floor is the build
  date. Moving the clock forward only makes valid certificates look
  expired. Chain validation deliberately does not refuse NTP time: boards
  without an RTC would then never validate a chain.
- **Public servers.** Ordinary public servers present classical (RSA /
  ECDSA) chains, and a default image accepts ML-DSA-65 only, in the chain
  and in the handshake signature. Reaching such a server needs an image
  built with `NEXUSAI_ALLOW_CLASSICAL=1`; a pin or anchor alone is not
  enough. `tools/bake_server_pins.py` says so when it sees such a chain.
- **Algorithms.** Default builds accept ML-DSA-65 certificate signatures
  only. A `NEXUSAI_ALLOW_CLASSICAL=1` build also accepts Ed25519, ECDSA with
  a P-256 or P-384 issuer key (SHA-256 or SHA-384), and RSA PKCS#1 v1.5 and
  RSA-PSS with 2048 to 4096-bit keys (SHA-256/384/512; PSS needs explicit
  SHA-2 parameters with MGF1 over the same hash). P-521 issuer keys and
  `id-RSASSA-PSS` keys are refused as `unsupported-algorithm`; for such a
  host, anchor a lower certificate with a supported key or use a leaf pin.
- **No CRL or OCSP.** The device fetches no revocation data. What exists
  since 2026-12-12 is an operator revocation list: `server-pin revoke-cert
  <sha256 of the certificate's DER>` (also pin-file line `* 4 <hex>` and
  `make flash SERVER_REVOKED="<hex> ..."`). A handshake whose Certificate
  message carries a listed certificate, leaf or intermediate, is refused with
  `certificate_revoked` before the pin or the anchor is consulted, in strict
  and permissive mode. `server-pin unrevoke-cert <hex>` lifts one entry at
  the local console only (never agent origin); both verbs are audited
  (`server_pin_revoke_cert`, `server_pin_unrevoke_cert`). The agent never revokes, and a
  certificate that is an installed pin or anchor is revoked at the local
  console only. The list holds at most 24 entries inside the 64-entry pin
  registry, and `server-pin status` shows `revoked-certs=`. The
  device learns of a revocation only when the operator tells it: a CA that
  revokes a certificate does not reach the device by itself.
- **Name constraints** on distinguished names (`directoryName`) are not
  compared: a CA that carries one is refused
  (`name-constraints-unsupported`), as is a constraint on any other name
  form (e-mail, URI) that a certificate beneath it actually carries.
- **Unknown critical extensions** on a certificate on the path are refused.
- **Permissive mode** (explicit operator opt-out, never the default, never
  under HIPAA mode) accepts a host that has neither pin nor anchor.

Frameworks: NIST SP 800-52 Rev. 2 §4.5, HIPAA §164.312(e)(1), IEC 62443-4-2
CR 1.9 / CR 4.1.

# Zero trust (zt)

## What it does

Protected HTTPS and gRPC endpoints identify a client by its certificate
fingerprint: SHA-256 of the cert DER, 64 hex chars. Every request is
checked fail-closed:

- Identity: no verified client cert = denied.
- Pinning: in strict mode only pinned fingerprints are accepted. Strict on
  with an EMPTY pin table denies every client.
- Revocation beats pinning: a revoked fingerprint is denied at handshake
  even if pinned, and its live HTTPS/gRPC sessions are terminated.
- Scope: each fingerprint carries a scope mask; a missing bit = denied.
- Session binding: the TLS identity is bound to the connection; drift
  mid-session is rejected.

Policy lives in `/etc/zt_client_pins.bin`, `/etc/zt_client_revoked.bin`
(signed) and `/etc/zt_cert_scopes.bin`, loaded at boot. A missing,
malformed, rolled-back or badly signed revoke list clears the revocation
table AND forces strict pinning on, so tampering cannot let a revoked
client back in. A v2 trust bundle with a client list replaces the pin and
scope files; local verbs then only tighten it.

## Commands

- `zt status` — strict on/off, pin / revoked / scope counts.
- `zt reload` — re-read all three policy files from disk.
- `zt list` / `zt add <64-hex>` / `zt del <64-hex>` / `zt clear` — pins.
- `zt strict on` / `zt strict off` — strict pinning.
- `zt rev-list` / `zt rev-add <64-hex>` / `zt rev-del <64-hex>` /
  `zt rev-clear` — revocations.
- `zt scope-list` / `zt scope-set <64-hex> <mask>` / `zt scope-del <64-hex>`
  / `zt scope-clear` — scopes. Mask is decimal or hex (`6` or `0x6`).

Scope bits: `0x1` health, `0x2` device status, `0x4` audit read,
`0x8` metrics stream, `0x10` logs stream, `0x20` inference stream.
Example: `0x6` = device status + audit read.

Fingerprints: exactly 64 hex chars, no separators.

## Why was my connection refused?

Work this in order:

1. `zt rev-list` — is the fingerprint revoked? Revocation wins over pins.
2. `zt status` — strict on? Then `zt list` must contain the fingerprint.
   Strict on + `pins count=0` refuses everyone.
3. `zt scope-list` — does the mask include the bit for the route used
   (e.g. audit read needs `0x4`)?
4. Did the client present a cert at all? Protected endpoints never fall
   back to anonymous access.
5. After a boot, `zt status` showing strict on with zero revocations may
   mean the revoke file failed verification (fail-closed) — check the
   security log, repopulate, then `zt reload`.

## Typical workflow

```text
zt strict on
zt add <fp-1>
zt scope-set <fp-1> 0x2
zt status
```

Compromised client: `zt rev-add <fp>` immediately, then confirm with
`zt status` and `zt rev-list`. `zt strict off` is for short maintenance
windows only.

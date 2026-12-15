# ECH-enabled web-search endpoint — server setup

How to stand up a self-hosted web-search endpoint that the device can use
with full traffic privacy: TLS 1.3 leaf pinning (server identity), ECH /
RFC 9849 (destination name hidden from the network), and an optional
CONNECT proxy (device IP hidden from the endpoint).

The on-device half is documented in the `network` on-device handbook
topic (`web-search`, `server-pin`, `web-search ech-config`). This document
is the server half.

## Requirements

- **OpenSSL 4.0+** on the server. ECH (RFC 9849) first shipped in OpenSSL
  4.0.0 (April 2026) — 3.x does NOT include it.
  - Debian/Ubuntu (when packaged): `apt install openssl` and verify with
    `openssl version` (must be >= 4.0.0).
  - From source:
    ```sh
    git clone --depth 1 --branch openssl-4.0.2 https://github.com/openssl/openssl
    cd openssl && ./Configure && make -j && sudo make install
    ```
  - macOS (dev): `brew install openssl@4` (keg-only; binary at
    `/opt/homebrew/opt/openssl@4/bin/openssl`). The repo's
    `make deps-macos` / `make deps-macos-install` targets check/install it.
- A TLS terminator that can hold ECH keys:
  - **Testing**: `openssl s_server -ech_key echconfig.pem` (used for the
    on-device interop validation of the kernel's ECH client).
  - **Production**: lighttpd built against OpenSSL 4.0 with ECH enabled
    (see the upstream TLS_ECH guide at
    https://redmine.lighttpd.net/projects/lighttpd/wiki/TLS_ECH), or any
    terminator exposing the OpenSSL 4.0 ECH API (`SSL_ech_set1_echkeys`).
- A SearXNG instance (the search backend the device queries).

## 1. Generate ECH keys + TLS cert

Use the repo helper (works on the server, or locally for testing):

```sh
scripts/ech_gen_config.sh <public_name> <outdir> [max_name_len]
# e.g.:
OPENSSL=/opt/homebrew/opt/openssl@4/bin/openssl \
    scripts/ech_gen_config.sh search-front.example.com /etc/ech 64
```

This produces:
- `echconfig.pem` — the ECH private key + ECHConfig (**secret**). Install
  into the terminator (`s_server -ech_key`, lighttpd's ECH key file, …).
- `server.crt` / `server.key` — a self-signed P-256 leaf. The device
  authenticates it by **leaf SHA-256 pin**, so a self-signed cert is fine
  (a real CA cert also works; pin whatever leaf you serve).
- The exact device console commands, including the pin fingerprint and
  the `web-search ech-config <base64>` argument.

Key rotation: regenerate with the same `public_name`, install the new
`echconfig.pem` in the terminator, and update the device with
`web-search ech-config <new base64>`. Re-pin only if the leaf cert
changes. Automate rotation with the same cadence as your cert renewal.

## 2. Run the backend (SearXNG)

```sh
docker run -d --name searxng -p 127.0.0.1:8080:8080 searxng/searxng
```

Enable the JSON API (the device speaks `?q=..&format=json`): in
`searxng/settings.yml` set `search.formats: [html, json]`.

## 3. Terminate TLS with ECH

Point the terminator at the ECH key pair and proxy to SearXNG:

- Testing: `openssl s_server -accept 443 -cert server.crt -key server.key \
    -ech_key echconfig.pem -tls1_3 -WWW`
- Production (lighttpd, against OpenSSL 4.0): follow the upstream TLS_ECH
  guide for the `ssl.ech.*` directives, then proxy `/` to
  `127.0.0.1:8080`.

DNS: publish the host normally (A/AAAA). A future device release will
fetch the ECHConfig itself from DNS HTTPS/SVCB records — for v1 the
config is installed out-of-band (`web-search ech-config`), so no DNS
changes are required today.

## 4. Device console

```
server-pin add <HOST> <leaf-sha256-from-step-1>
web-search configure https://<HOST>
web-search ech-config <base64-from-step-1>
web-search proxy <your-proxy-host:port>     # optional, hides device IP
web-search status                            # endpoint=... proxy=... ech=on(...)
web-search hipaa compliance requirements
```

`web-search status` must show `ech=on(public_name=...)`. A query failing
with `ech-rejected` means the server did not confirm ECH — check that the
terminator loaded the same `echconfig.pem` you pasted from (config_id
mismatches present exactly like that).

## 5. Verify interop locally (no hardware needed)

The kernel's ECH client was validated against OpenSSL 4.0.2's
`s_server -ech_key` in QEMU (HVF): handshake accepted, RFC 9849 §7.2
acceptance confirmation verified on-device, HTTP round-trip completed.
To repeat the smoke test yourself: generate a config with
`scripts/ech_gen_config.sh testlocal.example /tmp/ech`, run the
`s_server` line it prints, boot the device in QEMU, and run the console
commands from step 4 with `HOST=testlocal.example` (through a local
CONNECT proxy for name resolution, see the `network` handbook topic).

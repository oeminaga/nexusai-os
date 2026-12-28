# Network, firewall, SSH

## Interfaces (Orange Pi 5B)

- **Ethernet (RJ45)**: DHCP runs at boot on GMAC1 (RTL8211F or YT8531
  PHY), then gRPC/HTTPS come up on the lease. `net status` shows
  link/MAC/IP, `gmac` prints ring/PHY diagnostics.
- **WiFi**: the onboard AP6275P module is detected (`wifi on` shows
  "ap6275p (detected, FullMAC driver pending)") but cannot scan/connect yet —
  use Ethernet for connectivity.

## Status and reachability

- `net status` — link/IP summary (Ethernet + WiFi).
- `wifi status` — Wi-Fi link state.
- `net-reach <host>` — TCP SYN-and-RST reachability test (no payload). Runs
  the full network-policy gate: hostname allow-list before DNS, IP
  allow-list after DNS (defeats DNS rebinding). On REACHABLE it tells you
  which client to use next; on UNREACHABLE run `servers diagnose`.

## Firewall

- Full rule syntax, examples and persistence: `handbook show firewall`.
- `fw status` / `fw list` — enabled state, default policy, rules.
- With no rules nothing is filtered. After the first rule the default
  policy is Drop: every service port needs an `fw add ... allow` rule.

## SSH / SFTP

- SSH is key-based (`ssh-mldsa-65`, `mlkem768x25519-sha256`): no password
  auth by default; port 22 opens only when the required admin key is usable
  (`sshd status`). Brute-force throttling, bounded sessions.
- `ssh` / `sshd` / `sftp` commands manage client, server, and file transfer.

## DNS / time

- DNS and NTP clients are built in (`time status|sync|set`).

## Web search

- `web-search <query...>` — search the web; results print as a numbered
  title/URL/snippet list and the agent can call it as the `web_search` tool.
- `web-search configure <https-url> [api-key]` — set the endpoint. It must
  speak the SearXNG JSON API (`?q=..&format=json`); a self-hosted SearXNG
  instance needs no key, hosted instances take a bearer key.
- `web-search status` — shows endpoint + `key=set|unset` (never the key).
- HTTPS only, no plaintext fallback — queries may carry sensitive context.
  The endpoint host is auto-added to the NetPolicy allow-list on configure.
- **Cert pin or CA anchor required**: the TLS client does not carry a
  CA bundle — server identity is a leaf pin or a CA anchor (`add-ca`), and
  strict mode (every boot) REFUSES other hosts. Pin the endpoint first:
  `server-pin add <host> <leaf-cert-sha256-hex>` (get the fingerprint with
  `openssl s_client -connect <host>:443 </dev/null | openssl x509 -outform
  DER | shasum -a 256`), else every query fails with
  `tls-handshake-failed`.
- Config lives in `/etc/agentic/web-search.conf`: on default images
  (per-boot FS key) it evaporates at reboot — re-configure after boot.
- `configure`/`key` are secret-bearing: excluded from console history.

## Hiding the device IP (CONNECT proxy)

- `web-search proxy <host:port>` — route the search (and any other
  https_client traffic) through a plaintext HTTP CONNECT proxy: the search
  endpoint sees the PROXY's IP, not the device's. `web-search proxy off`
  disables; `web-search proxy` shows the current one. Persisted as line 3
  of the config file.
- What this does NOT hide: the destination hostname stays visible on the
  local network (CONNECT line + TLS SNI are plaintext), and the proxy
  operator sees every destination. End-to-end TLS 1.3 + leaf pinning is
  unaffected — the proxy cannot read content.
- A refused tunnel fails closed (`proxy-connect-failed`) — the device never
  silently falls back to a direct, IP-exposing connection.
- `out-of-memory`: the main heap has no room for a secure connection (`mem`
  shows it). `llm unload` frees the memory a loaded model holds.
- The configured proxy host is auto-added to the NetPolicy allow-list and
  its resolved IP gets a /32 CIDR entry, so LAN proxies (the realistic
  case) pass the anti-rebinding guard.

## Blending in (hiding agent behavior)

- Every search sends an ordinary desktop-browser User-Agent + Accept
  headers — a UA-less `Host`-only request is a bot fingerprint (and public
  instances often 403 it).
- Every search is delayed by a random 250–1500 ms so machine-instant,
  machine-regular request timing doesn't fingerprint the agent.
- The TLS ClientHello is blended too (2026-09-11): GREASE values
  (per-handshake random, RFC 8701), a mainstream-looking cipher list
  (inert TLS 1.2 entries — supported_versions pins 1.3 so they can never
  be negotiated), mainstream extension ordering, GREASE ECH (a fake but
  correctly-shaped `encrypted_client_hello` extension, like browsers send
  when they have no ECH config), and the full verified signature-algorithm
  set. JA3-style static fingerprints now vary per handshake instead of
  naming this OS.
- Honest limits (blending): query content is still visible to the endpoint
  (TLS hides it from the network, not from the search service), JA4-class
  analysis can still tell this is not literally Chrome (HTTP/1.1-only ALPN,
  no compress_certificate/PSK extensions — offering those would break the
  handshake, so the profile stays honest), and jitter decorrelates single
  requests only — it does not anonymize scheduled workflow traffic.

## Encrypted ClientHello (ECH, RFC 9849)

- `web-search ech-config <base64>` — install an ECHConfigList (e.g. from
  `openssl ech -ech_version 0xfe0d -public_name <name>` on your server).
  `web-search ech-config off` disables; status shows
  `ech=on(public_name=...,id=...)`. Persisted as config line 4.
- With ECH active, the real SNI travels HPKE-encrypted inside the
  ClientHelloOuter; network observers see only the public_name. The device
  verifies the server's acceptance signal (RFC 9849 §7.2) and fails closed
  (`ech-rejected`) when ECH isn't confirmed — never a silent plaintext
  fallback. The inner SNI's cert pin is checked as usual.
- v1 scope: out-of-band config only (no DNS SVCB/HTTPS fetching yet), the
  mandatory ciphersuite (DHKEM-X25519-HKDF-SHA256 / HKDF-SHA256 /
  AES-128-GCM), no HRR-with-ECH, no retry_configs.
- Server side: needs an ECH-capable terminator (OpenSSL 4.0+,
  nginx/lighttpd builds with ECH) holding the ECH private key.  Setup
  recipe: `docs/deployment/ech-server-setup.md`; key/cert generator:
  `scripts/ech_gen_config.sh`.
- Combines with the CONNECT proxy: proxy hides the device IP, ECH hides
  the destination name — together the local network sees neither.

## Medical-device (HIPAA) posture — decided in RFC 0003

- **Pinning is mandatory**: in `hipaa mode`, `web-search` refuses any
  endpoint without a leaf-cert pin (`hipaa-pin-required`, audited
  DlpBlock).  `server-pin add <host> <sha256>` first, always.
- **Self-hosted endpoints only**: production medical images must not use
  public/third-party search endpoints — query text may be PHI-adjacent.
  Enforce with a signed NetPolicy manifest (and lock down
  `/etc/agentic/web-search.conf`) instead of the dev auto-allow.
- **ECH + proxy are metadata privacy, not HIPAA controls** — recommended
  for internet-visible deployments; proxies only to YOUR infrastructure.
- **No query content in logs** (hard invariant).  Console command history
  keeps typed queries — treat it as PHI-adjacent for retention.
- **PHI in queries is policy, not code**: queries must not contain PHI or
  patient identifiers.
- Full rationale: `docs/rfcs/0003-web-search-medical-device-posture.md`.

## Notes

- TLS is 1.3 only (X25519MLKEM768, ML-DSA-65; classical only in
  `NEXUSAI_ALLOW_CLASSICAL=1` builds). No OpenSSL in the kernel.

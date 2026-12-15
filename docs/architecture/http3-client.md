# HTTP/3 client (QUIC v1)

Added 2026-11-16. Outbound HTTPS can use HTTP/3 (RFC 9114) over QUIC v1
(RFC 9000/9001/9002) in addition to HTTP/1.1 over TCP. It is **off by
default** and always falls back to TCP.

## Operator setting

| Command | Effect |
|---|---|
| `net http3` | mode, attempt/success/failure counters, remembered hosts |
| `net http3 off` | never use HTTP/3 (default) |
| `net http3 auto` | use HTTP/3 for a host after one of its TCP responses advertised `Alt-Svc: h3=":443"`, until the advertisement expires (capped at one week) |
| `net http3 on` | try HTTP/3 first for every HTTPS request |
| `net http3 probe <host[:port]> [path]` | one GET over HTTP/3 only, no fallback; prints status, bytes and time |

The mode persists in `/etc/http3.conf` (`mode=off|auto|on`). Every change
writes an `AuditAction::ConfigChange` row (`net_http3_mode`, or
`net_http3_mode_unsaved` when the write fails; SOC 2 CC8.1, ISO 27001
A.8.9). A probe adds its named host and resolved /32 to the NetPolicy
allow-list, like `web-search configure` and `llm remote` do.

## When HTTP/3 is used, and when TCP takes over

- HTTP/3 is skipped entirely when a CONNECT proxy or an ECH config is set:
  neither exists over QUIC here, and dropping them silently would undo the
  operator's privacy setting.
- The QUIC handshake has 3 s. Hospital networks often block UDP/443; on
  timeout, or any failure before the request was sent, the request goes over
  TCP and the host is skipped for HTTP/3 for 5 minutes (`skip=` in
  `net http3`).
- A non-idempotent request (POST) is never replayed over TCP once HTTP/3 sent
  it: a failure after that point is returned as an error.
- One QUIC connection at a time; a concurrent request uses TCP.

## Security properties (unchanged from TCP)

- Same TLS 1.3 client (`tls_client.rs` in QUIC mode): X25519MLKEM768 hybrid
  key exchange, leaf/SPKI pinning, mandatory CertificateVerify. Pinning is
  proven over QUIC by `make test-http3` (strict + no pin = refused).
- Same NetPolicy hostname and IP allow-list, checked before HTTP/3 runs.
- No 0-RTT, no session resumption, no server push, no connection migration.

## Code map

| Module | Role | Tests |
|---|---|---|
| `quic_packet.rs` | varints, headers, Initial keys, packet + header protection, Retry tag | RFC 9001 Appendix A vectors (`tests/quic_tests.rs`) |
| `quic_frame.rs` | frames, transport parameters | round trips, hostile ACKs |
| `quic_conn.rs` | sans-IO client connection: spaces, ACKs, RFC 9002 loss/PTO, NewReno, flow control, Retry, key update follow | interop (`tests/quic_interop.rs`) |
| `quic_tls.rs` | `TlsClientSession` (QUIC mode) as the connection's handshake | interop |
| `http3.rs` | HTTP/3 frames, control stream, QPACK (static table, capacity 0), Alt-Svc parser | RFC 9204 B.1, Huffman, interop |
| `hpack_huffman.rs` | RFC 7541 Huffman decoder shared with `http2.rs` | QPACK test |
| `http3_client.rs` | kernel glue: mode, Alt-Svc memory, UDP port, fallback rules, probe | `make test-http3` |

`make test-quic-interop` runs the host interop suite against
`tools/h3_test_server` (quic-go): handshake, GET, 256 KiB body, POST,
7% loss in both directions, Retry. `make test-http3` boots QEMU and probes the
same server through SLiRP. Both need Go.

## Limits

- IPv4 only; datagrams never exceed 1200 bytes (no path MTU discovery).
- Board (Orange Pi 5B): `net http3 probe` was run over a direct cable on
  2026-11-21. The first run failed with an idle timeout (fixed in commit
  7d34e044); the project site records the later run as working. No record
  is filed under `docs/evidence/board/`.

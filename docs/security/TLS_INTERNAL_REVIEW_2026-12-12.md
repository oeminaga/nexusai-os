# Internal TLS pre-audit review, 2026-12-12

Status: findings 1-11 fixed or narrowed (see "Fixed"); 12 is a policy note for the auditor. Not yet confirmed by the external audit.  An internal review by an AI coding agent, read-only,
at commit 8945bfb8, before booking the external audit
([`TLS_AUDIT_SCOPE.md`](TLS_AUDIT_SCOPE.md)).  It is NOT the external audit
and closes no release blocker.  Findings 1 and 2 were re-read and confirmed
by hand; the rest are as reported and should be confirmed when fixed.

| # | Sev. | Finding | Location | Fix |
|---|---|---|---|---|
| 1 | High | Server silently truncates decrypted application data when its 4 KiB receive buffer is full (`n = min(len, space)`, rest dropped, session stays up): bytes lost mid-stream on MLLP/DICOM/FHIR | `tls.rs` `decrypt_application_data`, `rx_buf: [u8; 4096]` | buffer >= 2^14+1 or stop decrypting while full; never truncate |
| 2 | Medium | After a fatal alert (bad Certificate / CertificateVerify) a Finished in the same record still moves the session to Established | `tls.rs` `handle_encrypted_handshake` loop, `handle_client_finished_body` | stop the loop when `state == Error`; require `WaitFinished` |
| 3 | Medium | No enforced handshake message order on server or client; unknown messages folded into the transcript; data after Finished in the same record ignored | `tls.rs` handshake loop, `tls_client.rs` dispatch | explicit expected-next-message state, `unexpected_message` alert |
| 4 | Medium | Client cannot reassemble a handshake message split across records (ML-DSA-65 chains > 16 KiB always split) | `tls_client.rs` handshake parse | handshake reassembly buffer |
| 5 | Medium | Client ignores post-handshake KeyUpdate; our own server sends one at 2^23 records, so long sessions break | `tls_client.rs` post-handshake | rotate read keys, answer `update_requested` |
| 6 | Low-Med | ECH ML-KEM public key not checked (FIPS 203 7.2); `encapsulate(...).expect` then panics the kernel on every use of a bad persisted config | `ech.rs` config parse, `hpke.rs` encap | key check at parse; return `Result` |
| 7 | Low | Client Finished compare is variable time and accepts verify_data longer than 32 bytes; server drops a wrong-length Finished with no alert | `tls_client.rs` Finished check, `tls.rs` | exact length + `subtle::ConstantTimeEq`; `decode_error` alert |
| 8 | Low | Record padding not stripped before reading the inner content type; oversize plaintext not refused | `tls.rs`, `tls_client.rs` record decrypt | strip zeros (RFC 8446 5.4), `record_overflow` |
| 9 | Low | ClientHello declared length ignored (trailing bytes hashed); hello split across records refused; no HelloRetryRequest | `tls.rs` ClientHello path | honour length, reassemble, reject trailing data |
| 10 | Low | Fatal alert with close_notify description ends as Closing; post-handshake ChangeCipherSpec ignored | `tls.rs` alert / CCS handling | treat as Error / `unexpected_message` |
| 11 | Low | Leaf certificate not required to be non-CA; IPv6 literal hosts never match iPAddress SANs (fails closed) | `x509_chain.rs` | refuse `is_ca` leaf; parse IPv6 |
| 12 | Info | Client sequence counter has no cap (unreachable); `getrandom` keeps serving from the DRBG when the hardware source fails health (documented policy) | `tls_client.rs`, `rng/mod.rs` | mirror `TLS_SEQ_LIMIT`; state the policy to the auditor |

## Fixed

- **1** - the receive buffer grows instead of truncating; past
  `RX_HARD_CAP` (64 KiB unread) the session ends with a fatal alert.
  While testing it a second defect showed: `feed_data` refused a single
  feed holding several complete records (it checked the whole input
  against the one-record bound); it now takes the input in slices and
  drains complete records after each.  Test
  `tls_server_handshake_tests::app_data_is_never_truncated`.
- **2** - the handshake loop stops when the session left `WaitFinished`,
  and the Finished handler requires `WaitFinished` and sends `decode_error`
  for a wrong length.  Test `finished_after_fatal_alert_does_not_establish`
  uses a Finished that is valid for the transcript; it fails on the old
  code and passes on the fix.

- **3** - server: the client flight must be Certificate, CertificateVerify
  (when the Certificate carried one), Finished; unknown messages, a
  non-handshake inner type and bytes after the Finished draw
  `unexpected_message`.  Client: EncryptedExtensions exactly once and
  first; a second Certificate or one after CertificateVerify, and unknown
  types, are refused; Finished must end its batch.
- **4** - client reassembles handshake messages across records (64 KiB
  cap); a key change with bytes waiting draws `unexpected_message`.
- **5** - client handles KeyUpdate: rotates its read key, answers
  `update_requested` and rotates its write key; other post-handshake
  messages except NewSessionTicket are refused.
- **6** - the ECH ML-KEM key passes the FIPS 203 check at parse time, so
  the `expect` in `hpke::dhkem_encap_with` cannot fire on a stored config.
- **7** - client Finished: exactly 32 bytes, constant-time compare.
- **8** - both sides strip record padding; all-zero plaintext draws
  `unexpected_message`, content over 2^14 `record_overflow`; unknown inner
  types are refused.
- **9** - the server collects the ClientHello by its declared length,
  across records (64 KiB cap), and refuses trailing bytes.  Still no
  HelloRetryRequest: a client with no usable key share is refused
  (interoperability, not security).
- **10** - a fatal alert always ends in Error; a ChangeCipherSpec after the
  handshake draws `unexpected_message`.
- **11** - a CA certificate is refused as the server leaf (after the
  pinned-leaf shortcut: a fingerprint-pinned leaf is trusted as itself);
  an IPv6 literal never matches a dNSName.  No fixture test for the CA
  leaf yet (needs a regenerated fixture, OpenSSL >= 3.5); IPv6 iPAddress
  SANs are not supported (IPv4-only stack).
- **12** - client sequence counter capped at 2^24 like the server.  The
  `getrandom` behaviour on a failed hardware health test is unchanged
  policy; state it to the auditor.

Evidence: host tests `real_modules` (266, incl. new server tests
`record_padding_and_alert_rules`, `client_flight_order_is_enforced`,
`client_hello_length_is_honoured`), `tls_client_certverify` (36, six new),
`x509_chain_tests` (31), `quic_interop` (8); `make test-medical-e2e` PASS
(OpenSSL mTLS clients on FHIR 8443, MLLP 2575, DICOM 11112, 11073, incl. a
client without a certificate).  Board untested.

Checked and found correct: server sequence cap and nonce XOR, server
KeyUpdate, constant-time server Finished, key-share duplicate/length and
X25519 contributory checks, CertificateVerify context and ML-DSA-65 length,
client refusal of a Finished without a verified CertificateVerify, X.509
wildcard / name-constraint / pathLen / EKU logic, pin-before-anchor
precedence.

Not reviewed: `tls_pqc.rs` internals, extension parser duplicates, client
ServerHello / HRR / downgrade sentinel, client authentication flight, QUIC
paths, ECH acceptance, HPKE `seal_seq`, RNG internals, key-schedule labels
beyond a spot check, secret zeroization.

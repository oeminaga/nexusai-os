# Wi-Fi Enterprise (802.1X) on the Orange Pi 5 Plus

The Orange Pi 5 Plus software station (RTL8852BE, feature `wifi-rtl8852be`)
joins WPA2-Enterprise and WPA3-Enterprise networks with two EAP methods:

- **EAP-TLS**: the device proves itself with a client certificate and key.
- **PEAPv0 with EAP-MSCHAPv2**: user name and password inside a TLS tunnel.

EAP-TTLS, EAP-FAST, WPA3-Enterprise 192-bit (Suite B) and Fast Transition
are not built. Status: tested on the host against OpenSSL only
(`tests/wifi_eap_tests.rs`). It has not joined a real Enterprise network or
run against FreeRADIUS or NPS, and it has not run on the board.

For a network with only a password, and for joining at every boot, see
[wifi-5-plus.md](wifi-5-plus.md).

## Before you start

1. **Set the clock.** The RADIUS server's certificate is checked against the
   device clock. Without a clock the command is refused. Run `time sync` over
   wired Ethernet, or `time set <UTC> CONFIRM`.
2. **Copy the files to the device** (for example with SFTP into `/var`):
   - `ca=`: the CA certificate that issued the RADIUS server's certificate
     (PEM or DER, one or more certificates). Required.
   - for EAP-TLS, `cert=` (client certificate, the chain can follow the leaf)
     and `key=` (its private key: RSA 2048 to 4096 bits, or ECDSA P-256, not
     encrypted).

   Each file must be readable under the filesystem ACL and at most 64 KiB.
   Paths are absolute.
3. **Know the server name** the RADIUS certificate carries (its DNS name).
   `server=` is required, because any certificate from a public or company CA
   would otherwise be accepted for any server.

## Commands

```
wifi enterprise [--wpa3] <ssid> peap identity=<user> [anon=<outer identity>] ca=</path/ca.pem> server=<radius name> password=<password>
wifi enterprise [--wpa3] <ssid> tls identity=<id> cert=</path/client.pem> key=</path/client.key> ca=</path/ca.pem> server=<radius name>
wifi status
wifi disconnect
```

- `password=` takes the rest of the line, so a password may hold spaces. It
  must come last.
- `anon=` is the outer identity sent before the tunnel exists (for example
  `anonymous@example.org`). Without it the real identity is sent in the clear.
- `--wpa3` requires Protected Management Frames and joins only an access point
  that offers them. Without `--wpa3` the station still prefers AKM 5
  (802.1X-SHA256) with PMF where the access point offers it. Once an access
  point has sent WPA3-Enterprise Transition Disable, PMF stays required for
  that network.

`wifi status` shows `eap=<method>`, `ems=on` when the TLS session used the
extended master secret, and on a failure `eap_fail=<reason>` and
`eap_failures=<n>`.

## Rules the device keeps

- The RADIUS certificate must chain to `ca=` and name `server=`, and the
  device clock must fall inside its validity. There is no "accept any
  certificate" option.
- Credentials and the client key are kept in RAM only. They are not written
  to the filesystem, and the key file's bytes are wiped once parsed. A reboot
  forgets them.
- The command line is not kept in console history, and level-3 interaction
  text capture skips it.
- An agent-origin line cannot join, configure or leave a network. It may read
  `wifi status` and `wifi scan`.
- After three password refusals in a row the station stops trying, so the
  account is not locked by repeated attempts. `wifi status` says so. Run
  `wifi enterprise` again after fixing the cause. An attempt counts once
  the password proof has reached the server: a refusal inside the
  server-authenticated tunnel, or a bare EAP-Failure while the verdict on
  the password is still open and the server then stays silent for 1.5
  seconds (a forged failure loses to the server's own answer).
  This rule guards against a mistyped password. It is not a defence
  against someone in radio range: sign-in messages before the keys exist
  are unprotected, so such a person can always end an attempt or keep one
  from counting, and can lock the account directly by trying the user name
  at the same access point. An EAP-Failure or TLS alert before that is
  unprotected and anyone in radio range can forge one, so it only makes the
  station wait and try again.
- A step that gets no answer for 10 seconds ends the attempt with
  `eap-timeout`.

## Cryptography outside the kernel's usual set

802.1X uses what the RADIUS server speaks, so this path alone carries a
TLS 1.2 client (ECDHE X25519/P-256, AES-GCM only), RSA PKCS#1 v1.5 client
signatures, and, for MSCHAPv2 inside the PEAP tunnel, MD4, DES and SHA-1.
The rest of the kernel stays TLS 1.3 with post-quantum key agreement. See the
scoped exception in `docs/compliance/CRYPTO_MODULE_STATEMENT.md` §2.2.
PEAP-MSCHAPv2 is the weaker method: its security rests on the server
certificate check. Use EAP-TLS where the network allows it.

## Code

| File | Role |
|------|------|
| `src/drivers/wifi_eap.rs` | EAP peer: identity, EAP-TLS, PEAPv0, retransmission, MSK |
| `src/drivers/wifi_tls12.rs` | TLS 1.2 client used only by EAP |
| `src/drivers/wifi_mschapv2.rs` | MSCHAPv2 (RFC 2759) and its keys (RFC 3079) |
| `src/drivers/wifi_sta.rs` | network choice, EAPOL, 4-way handshake keyed from the MSK |
| `src/kernel/cli.rs` | `wifi enterprise` |

Tests: `cargo test --target host-tuple --features host-unit-tests --test
wifi_eap_tests` runs the station end to end against `openssl s_server` as the
RADIUS server (EAP-TLS with WPA3-Enterprise, PEAP with and without crypto
binding, a refused password, no clock). It needs `openssl` on the PATH.

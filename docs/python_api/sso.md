# `sso` — people sign in to an app with their organisation's account

- **Source:** `micropython_port/sso.py`
- **Import:** `import sso`
- **Native FFI:** `_sso` (`src/kernel/sso_ffi.rs`)
- **Category:** Networking

## Overview

`sign_in` shows a QR code and a short code on the display. The person scans it,
signs in on the phone, and the app gets name, email and groups. The password is
never typed on the device and the app never sees it.

The protocol is OpenID Connect with the device flow (RFC 8628). SAML is not
built in: an organisation that has only SAML puts a sign-in server such as
Keycloak in between, which speaks SAML on its other side.

This is the app's own sign-in. It gives no rights on the device: it does not
replace `--by <user> <password> <code>`, and it opens no patient records and no
stored DICOM pictures to the app.

Tested in QEMU with a stand-in server of this project (`make test-app-sso`).
Not yet tested on a board or with a real sign-in server.

## Function

`sign_in(issuer, client_id, scope='openid profile email', title='Sign in')`

| Parameter | Meaning |
|---|---|
| `issuer` | Address of the sign-in server, exactly as it names itself (`issuer` in its `/.well-known/openid-configuration`) |
| `client_id` | The name under which the app is registered there |
| `scope` | What to ask for, separated by spaces; `openid` must be in it |
| `title` | Heading of the sign-in screen |

Returns a `User`, or `None` when the person pressed ESC, said no on the phone or
took too long. It fills the whole screen and waits, so call it before your
window opens, or draw the window again afterwards.

## User

| Member | Meaning |
|---|---|
| `name` | Full name, else the user name, else `''` |
| `email` | Email address or `''`. It can change: do not use it as a key |
| `groups` | List of the `groups` claim, else `[]` |
| `subject` | The identifier that stays the same for this person at this server |
| `claims` | Everything the server said about the person, as a dict |

The tokens of the server are not kept. There is no "stay signed in" and no
sign-out: drop the `User` when the person leaves.

## Errors

`sso.Error`, with the reason as text: the server cannot be reached, is not
trusted or not allowed, refuses the app, or gives an answer that is not for this
app; or the clock of the device is not set.

## Set up the sign-in server

1. Register the app as a public client (no client secret) and allow the
   **device authorization flow**. In Keycloak this is the client setting
   "OAuth 2.0 Device Authorization Grant".
2. If the app needs groups, let the server put a `groups` claim into the
   **ID token**. Name and email must be in the ID token too: `sso` asks for
   nothing else. A server that leaves them out gives `''`.

## Set up the device

1. Set the clock (`time status`).
2. Trust the server: `server-pin add <host> <sha256 of its certificate>`, or
   `server-pin add-ca` for a certificate authority of your own
   ([guide](../security/OUTBOUND_TLS_SERVER_AUTH.md)).
3. Put the server's name on the outbound allow-list with the signed network
   policy: `make ops-bundle SIGNER_ID=<id> HOSTS=<host>,<host>`. The new policy
   replaces the old list, so name every server the device needs. A server with a
   private address (10.x, 192.168.x) also needs `CIDRS=<address>/32`. An app cannot
   do this itself.
4. The server must offer TLS 1.3 with post-quantum keys and an ML-DSA-65
   certificate. Most sign-in servers, and the large cloud ones, do not yet. Put a
   small TLS proxy of your own in front (its name is then the `issuer`, which the
   sign-in server must be told), or build the image with
   `NEXUSAI_ALLOW_CLASSICAL=1`, which allows classical keys for the whole device.
5. A signed app needs the right `network-out` in its manifest.

A script cannot sign anybody in while patient records are held in memory.

## Example

[`examples/nxtools/staff-sign-in`](../../examples/nxtools/staff-sign-in/main.py)
is a whole app.

```python
import sso

try:
    user = sso.sign_in('https://login.example.org', client_id='ward-tablet')
except sso.Error as e:
    user = None
    problem = str(e)
if user and 'nurses' in user.groups:
    open_the_window(user.name)
```

Do not `print` names: the console is logged.

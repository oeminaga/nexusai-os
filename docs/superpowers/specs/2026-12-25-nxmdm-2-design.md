# Device management, version 2 (`nxmdm 2`)

Status: approved by the owner on 2026-12-25. Step 1 (server TLS) in work.
Date: 2026-12-25

"Owner" marks what the owner decided. "Call" marks a choice made by the author
of this document; the owner can overrule it.

## 1. Purpose

A hospital or vendor manages many NexusAI devices without going to each one:
which app starts, which apps must be there, one-time commands, and a lock. The
device fetches its profile itself and reports what it did. (Owner: add MDM
profiles and MDM support, with a protocol of our own if no standard fits.)

No standard fits. Apple MDM, Intune and Android Management cannot enrol another
operating system. OMA LwM2M is the closest open one, but its mandatory
transport conflicts with this system's TLS 1.3 and post-quantum defaults. The
research is summed up in section 3.

Goals

- One signed profile per device, fetched over the connection that already
  carries the certificate bundle.
- An answer for every command: what happened, not only that it was sent.
- A lock that an administrator can set and lift from a distance. (Owner)
- No management action disturbs a device that is in use on a patient.

Not goals

- Remote wipe. Left for later. (Owner) See section 11.
- Installing apps or updating the OS through a profile. Packages and OTA do that.
- Enrolling in, or being managed by, a third-party MDM product.
- Free commands or scripts in a profile.

It has failed if a management action restarts, freezes or covers a device in
clinical use, if someone who controls only the server can change a device, or if
the server shows "done" for something that did not happen.

## 2. What is there today

- `nxmdm 1` (2026-12-13): a signed text file, pushed over SSH, applied at the
  idle console prompt. No network fetch, no server.
- `cert sync`: the device calls `server/certsvc` every 6 hours over mutual TLS,
  with a pinned server, back-off, and rules that hold it back while a patient
  screen, video, recording or USB share is active.
- `certsvc`: tenants, boards, two-person approval, hash-chained audit.

Faults in version 1 that version 2 removes

| Fault | Answer in version 2 |
|---|---|
| `device *` with `reboot` can restart every device | Not allowed (MD12) |
| No expiry: an old signed file works for ever | `expires` is required |
| `run-app` is audited as a success before it runs | A result per command, written after it ended |
| The key also signs agent packages and other settings | Its own signing key |
| A device whose startup app never ends looks only at boot | It also looks while that app waits for input |
| A required app is matched by name only | Optional SHA-256 |

**The existing check-in does not work in a default build.** `certsvc` offers
only classical key exchange; since 2026-12-03 a default device accepts only
X25519MLKEM768 and an ML-DSA-65 server certificate. Tested on 2026-12-25 with
`make test-cert-sync` (QEMU and Docker) at 7dcec843, after repairing the test's
outdated bundle reader:

| Device build | Result |
|---|---|
| Default | No bundle in 240 s, three attempts |
| Same, with `NEXUSAI_ALLOW_CLASSICAL=1` | Bundles fetched and installed; stopped later at the "oversize" case, where the test still uses the old size limit |

So devices built since then do not receive certificate renewals or revocations
from the server. This needs fixing with or without device management.

## 3. Approaches

| Approach | Trade-off | Outcome |
|---|---|---|
| A. `nxmdm 2`, fetched from `certsvc` | Reuses the identity, connection, approval and audit that exist; only our own server speaks it | **Chosen (owner)** |
| B. An LwM2M client | An open standard with ready servers; needs DTLS or TLS 1.2 with a cipher this system refuses, and a second security model | Rejected. A translator on the server stays possible |
| C. Keep pushing files over SSH | Almost no work; no status, every device must be reachable from outside | Rejected as the only way; it stays as a second delivery path |

## 4. Trust

- **The signature is the authority, not the server.** Profiles are signed
  offline (Ed25519 and ML-DSA-65, the existing NXSC form). `certsvc` stores and
  hands out the file and never holds the private key. A taken-over server can
  withhold a profile; it cannot make one.
- **New key role `ManagementVerify`** with its own Ed25519 and ML-DSA-65 slots,
  baked like the config key. The config key no longer signs profiles. Without a
  management key in the image, no profile is accepted. (Call)
- **Each hospital keeps its own private key.** (Owner) An image trusts one
  management key, so every hospital has its own image, and a file signed for one
  hospital means nothing at another. The hospital makes the key pair with the
  host tool on its own computer, signs there, and gives the vendor only the
  public half for the image. NexusAI never holds it and cannot sign for a
  hospital or restore a lost key. `certsvc` refuses to register one public key for two tenants. A second,
  "next" key slot in the image allows a key change without a gap; a lost key
  without a next key needs a new image.
- **`nxmdm 1` files are refused** after this change (MD01). Version 1 never ran
  on a board, so there is nothing to migrate but the state file: `seq` and the
  last command id are carried over. (Call)
- **The device must keep its state across a restart.** On an image whose file
  system key changes at every boot, the applied `seq` is lost, and a fetched
  `reboot` would run again after every start, for ever. On such an image the
  device does not fetch, and a pushed profile with a command or a lock is
  refused (MD13). `mdm status` says why. (Call)
- Agent-origin lines can read `mdm status` and nothing else. The delivery folder
  stays closed to the agent.

## 5. The profile

```
nxmdm 2
device ward3-bed2
seq 5
expires 2027-01-31T00:00Z
startup app door-alert
require app door-alert sha256 <64 hex digits>
require app stock-count
lock off
command 1 run-app door-alert
command 2 reboot
end
```

- `device`, `seq` and `expires` are required. Limits, name rules, comments,
  `end`, and "an unknown line refuses the whole file" stay as in version 1.
- `expires` is UTC, to the minute. The host tool writes 30 days by default and
  refuses more than 365. A device without a set clock does not apply the profile
  and tries again later (MD11); this is not a lasting refusal.
- Expiry stops a profile from being **applied** and a waiting command from being
  started. Settings already applied stay. A date passing must never change a
  device in use. (Call)
- `lock on` / `lock off`; no line means unchanged, as for `startup`.
- `device *` may carry `startup` and `require` only (MD12).
- The app SHA-256 is the digest that signed Python apps already use
  (`app_code.rs`), or the file's SHA-256 for a Wasm app.

New refusal codes; MD01 to MD10 keep their meaning:

| Code | Meaning |
|---|---|
| MD11 | Expired, or the clock is not set (the report says which) |
| MD12 | `device *` with a command or a lock |
| MD13 | This image does not keep its state across a restart |

Parser, state, report and decisions go into a small crate, `crates/nxmdm`
(`no_std`, no unsafe code), used by the kernel **and** by `certsvc`, so both
read a profile the same way. The Python tool stays a mirror held by the shared
fixtures. (Call)

## 6. Commands and their results

States in the report, one line per command:

`waiting` · `needs-person` · `started` · `done` · `failed` · `expired` · `unknown`

- The `started` state is saved **before** a command runs, so none runs twice. A
  command found as `started` after a power cut is reported as `unknown` and is
  not repeated. A `reboot` found as `started` at the next boot is `done`.
- Commands run in file order. One that waits holds back the later ones.
- A profile with a higher `seq` replaces waiting commands; they are reported as
  `expired`.
- `run-app` needs the idle console prompt. It never closes a running app.

### Restart

(Owner: a clearly idle device may restart with nobody there. What counts as
clearly idle is a Call.)

- The device restarts by itself only when it is **clearly idle**. Otherwise the
  command becomes `needs-person`: a person types `mdm reboot` at the device's own
  console, or it waits until the device is idle or the profile expires.
- Clearly idle means **all** of these. Whatever cannot be read counts as in use.
  - the console prompt is showing, no app or window is open
  - no key, pointer or touch input for 10 minutes
  - no patient screen, video, recording or USB share, and no "do not interrupt"
  - no HL7, DICOM, 11073 or FHIR client connected now or in the last 15 minutes
  - no connected sensor, no live safety display
  - no unconfirmed send to an EHR, no open records session
  - no update being installed, no model answering
  - the device does not hold the outputs of a redundancy group
- The rule is one pure function with a table test. It is **not** a proof that no
  patient depends on the device, and no text may say so.
- The 10-second notice on the console stays. New: any key during it stops the
  restart, and the command becomes `needs-person`.
- `mdm reboot` needs no sign-in, because whoever is at that console can already
  type `reboot`. It is refused over SSH and for the agent.
- A device whose app runs all day is never clearly idle, and nothing is drawn
  over the app. The server shows `needs-person`; staff close the app when it is
  safe and confirm at the console. This is intended.

## 7. Lock

(Owner: included. The details are Calls.)

A lock stops people at the device from using it. It never takes away what is
already running for a patient.

**While locked**

- The local console, by serial line and attached keyboard, accepts only
  `mdm status`, `mdm unlock`, `mdm reboot`, `startup run` (owner, 2026-12-25:
  staff may start the closed startup app again) and `help`. Everything else answers
  `locked by management`, before history, chat, the agent and any waiting
  question see the line.
- Nothing new starts from the device itself: no app, window, workflow, agent task
  or USB share, by touch, key or schedule. The startup app is the one exception.
- `run-app` in a profile is `failed-locked`. It does not wait, so it
  does not hold back a later restart.
- The idle screen shows `LOCKED`, the device id, and how to unlock.

**What goes on**

- A running app or patient screen stays open and usable, with nothing drawn over
  it. The lock is felt when that app ends.
- Alarms, medical listeners, sensors, the safety link, logging and the check-in.
- The startup app still starts after a restart, so a locked bedside monitor that
  lost power comes back. To stop that too, send `startup off` with the lock.
- `startup keep <name>` (owner, 2026-12-25) starts it again whenever it ends.
- SSH for administrators, with everything it can do today, to repair the device.
  The lock is a gate on the device's own input, not on key-authenticated remote
  access. `mdm unlock` is refused over SSH; use a profile.

**Lifting it**

- A newer profile with `lock off`; or
- `mdm unlock --by <admin> <password> <code>` at the device. This is needed when
  the network is down and a device is needed at the bedside. It is audited and
  reported as `lock off local`. The same profile does not lock it again; a newer
  one can.
- A device without any user account can be unlocked only by a profile. The
  server page says so before the lock is sent.

**What the lock is not:** it does not protect the data on a stolen device. The
storage card can be taken out, and on present images the key is in the image or
on the card. The guide and the server page must say this next to the lock
button.

The lock state lives in the kernel-only state file. A file that exists but
cannot be read keeps the device **locked if the last readable copy said so, and
unlocked otherwise**; two copies are kept. A damaged file must not shut staff
out of a device that nobody locked.

If neither copy can be read, no profile is applied (MD09), because `seq` and the
command ids are unknown. `mdm reset --by <admin> ...` at the local console starts
a new state. It takes the `seq` and the last command id the Admin types as the new
floors, so an old profile or command cannot come back, and it is audited.

## 8. The check-in

Same host, pin, device certificate, budget, back-off and hold-back rules as
`cert sync`, and never at the same time as it.

| Request | Answers |
|---|---|
| `GET /v1/boards/self/profile?after=<seq>` | 200 profile and signature; 204 nothing newer, also when `after` is above the newest one offered (it may have been withdrawn); 404 none yet; 400 malformed; 403, 503 as for the bundle |
| `POST /v1/boards/self/report` (text, at most 32 KiB) | 204 stored; 400 not a report, or another device id; 403; 413; 503 |

- The 200 body is `NXMP0001`, two 32-bit little-endian lengths (profile,
  signature), then the two parts. The device writes them to the delivery folder
  and goes through the same check as a pushed file. There is one way in.
- First check-in after boot. Then every 15 minutes while the device sits at its
  idle prompt, and every 6 hours, as today, while any app is open. A check-in
  holds the screen for up to 15 seconds when the server is slow, so an open app
  must not pay for it more often than now. Both with a random spread of a fifth;
  failures back off up to 6 hours. (Call)
- The report goes out when it changed, and once a day.
- A device that shows a patient screen all day does not check in while it does,
  the rule accepted on 2026-11-26. So a lock can arrive late or not at all. The
  server shows when each device was last seen and never shows a lock as active
  before the device reported it.
- `mdm sync` at the console runs one now.

The report (`nxmdm-report 2`) adds to version 1: the `expires` of the applied
profile, the lock state, one line per command, and each app's SHA-256. It holds
identifiers only: no patient data, no file contents, no user names.

## 9. The server

- **Post-quantum TLS on the board listener.** Move the TLS provider from `ring`
  to `aws-lc-rs`, which has X25519MLKEM768 and ML-DSA in the rustls version in
  use, and give the listener an ML-DSA-65 certificate, which devices pin. The
  device is not weakened. A short trial comes first: a default kernel must
  complete a check-in against it. `aws-lc-rs` needs a licence entry in
  `deny.toml` like the one for `ring`; hosted only, never shipped, as decided on
  2026-11-28. The optional ring-free build has no post-quantum key exchange;
  it keeps building, and refuses to start the board listener with a clear message.
- **Device certificates stay classical for now** (P-256 or RSA), because
  `certsvc` checks and issues only those. The key exchange and the server's
  proof are post-quantum; the device's own proof is not. The crypto statement
  must say so.
- **Tables** (new migration, rights for `certsvc_app`): management settings per
  board (device id), profiles (never changed after upload), requests, last
  report, and a history of changes.
- **Pages for a tenant:** device list (last seen, applied `seq`, compliant,
  lock state), upload, approve, withdraw, one device's history.
- **`device *` is not accepted by the server.** It stays for files pushed by SSH,
  because one `seq` for all devices and one per device cannot be mixed.
- **Upload:** the server parses the file with `crates/nxmdm`, checks the
  signature against the tenant's registered public key, checks that the device
  id belongs to that board, and that `seq` is higher than any before.
- **Approval:** a second person approves every profile. Unlike certificate
  requests, a tenant cannot switch this off, as for recovery keys today.
  The approver sees the parsed content, with `reboot` and `lock on` marked.
- **Withdraw** stops handing out a profile. It cannot call back one already
  fetched; the page says so.
- Registering a tenant's public key is an operator console command, audited.
- Every step is in the tenant's audit chain. A board's report adds a row only
  when its outcome changed.

## 10. Tests and evidence

- Host tests for the crate: parser, state changes, power cut at every step, the
  idle table, and the lock's command filter. One fuzz target for profile and
  report.
- `make test-mdm` extended: results, expiry, `needs-person`, lock with a running
  app, unlock, restart while locked, damaged state, agent refused, a volatile
  image refused.
- A new Docker test, `make test-mdm-sync`: default kernel (no classical switch)
  against the real `certsvc`: upload, second approval, fetch, report, lock,
  withdraw, revoked board, tampered file.
- `make test-cert-sync` must pass again in a default build. Its outdated size
  limit is corrected in step 1.
- UCF control, risk and hazard entries, marked provisional. Nobody but the owner
  signs a clinical hazard.
- Board: a test sheet is written; until it is run, everything is called
  board-untested.

## 11. Left for later

- **Wipe.** On images with a built-in storage key there is nothing to erase that
  would make the data unreadable, and where the key is on the card, a thief can
  copy it first. It needs a key tied to the hardware. `wipe` stays an unknown
  verb and refuses the file.
- Groups of devices with one upload, post-quantum device certificates, an LwM2M
  translator, app installation.

## 12. Order of work

Each step works and is tested by itself.

1. Post-quantum TLS on the server; `make test-cert-sync` passes in a default build.
2. `crates/nxmdm`, version 2 of the profile, the new key, command results and the
   restart rule, still delivered by SSH.
3. Lock.
4. Check-in and report on the device, the two routes and the tables.
5. Server pages with approval, guides, compliance entries.

Compared with the order given in the conversation, the TLS work comes first
because everything after step 3 depends on it, and lock comes before the server
because it can be tested without one.

# USB MTP recording export — design

Date: 2026-11-15. Status: design, awaiting approval. Target: Orange Pi 5B
(RK3588S) first; other RK3588 boards later.

## Intent

A clinician plugs the board into a workstation with a USB-C cable and copies
exported recordings off it, the way files come off a phone: the board shows up
in the file browser, the clinician drags files out. It must do this without
breaking HIPAA / HITECH: every person identified, only authorized roles, only
the data meant to leave, every file logged, and the copy protected after it
leaves the device.

## Goals

- The board enumerates on a PC as an MTP device ("NexusAI Recordings") on the
  5B's USB-C data port. Windows Explorer works with no install; Linux via
  libmtp/gvfs; macOS via a third-party MTP app (OpenMTP), documented.
- Access only after an authenticated sign-in **on the device** by a registered
  user whose role is `Clinician` or `Admin`, with TOTP MFA (`auth::mfa`).
  `Patient` is excluded even though it holds `ExportPatientData`: recordings
  carry no patient association, so a patient would see everyone's exports
  (user decision 2026-11-15; per-patient scoping is a later project).
- Device user management, which does not exist today and is in scope
  (user decision 2026-11-15): a persisted user store with usernames, password
  and authenticator enrolment, and Admin-only, audited `user` verbs.
- Read-only. The PC can list and read; every write-class MTP operation is
  refused.
- Only the export folder is visible (minimum necessary, §164.502(b)).
- One audit row per file transfer (who, which file, bytes, outcome, session) in
  the existing hash-chained audit log (§164.312(b)).
- Exported files are encrypted by default so a lost workstation or stick is
  not a reportable HITECH breach (HHS safe harbor). Plain export is an
  audited, Admin + step-up-MFA site setting for sites that attest their
  workstations are encrypted.
- Session ends on cable unplug, idle timeout, maximum duration, or an explicit
  stop on the device (§164.312(a)(2)(iii) automatic logoff).

## Non-goals

- Writing to the device from the PC (no upload, delete, rename, mkdir).
- Browsing the whole filesystem, logs, models, `/etc`.
- USB mass-storage (block device) export — ruled out, see Approaches.
- SuperSpeed (USB 3) in the first version; USB 2.0 High-Speed (~30-40 MB/s)
  is enough for recordings. SuperSpeed is a follow-on.
- Boards other than the 5B in the first version (code stays board-gated so they
  can be added).
- A desktop viewer/decrypt app of our own.

## Anti-goals (failure even if it "works")

- The board drives 5 V VBUS into a PC's port. This is a hardware-damage
  hazard and the first thing the design must make impossible.
- Any byte of a recording reaches the PC before the sign-in succeeds.
- A transfer that is not in the audit chain.
- Plaintext export without a recorded, MFA-approved site decision.
- A write path from the PC into the device (malware on a workstation must not
  be able to plant or alter files on a medical device).
- Shipping it on by default: the feature is a new way for patient data to
  leave, so it is compiled in only with its feature and starts disabled at
  runtime.

## Constraints and current state

- `src/drivers/usb_dwc3.rs` drives every DWC3 instance in **host** mode only
  (`GCTL_PRTCAPDIR_HOST`, line ~213); xHCI does the rest. No device-mode code,
  descriptors or endpoint handling exist.
- On the 5B, the USB-C data port is the usbdrd3 **OTG0** controller
  (`RK3588_USB3_OTG0_BASE` = 0xFC00_0000). Boot switches its 5 V VBUS on via
  GPIO3_C0 (`usb2phy_rk3588::enable_otg_vbus`, called from `main.rs` ~2299)
  unconditionally. The board is powered from its separate power-only USB-C
  jack, so the data port is free to act as a device. **The builder must
  confirm this port mapping against the 5B schematic / vendor DT before any
  device-mode code is run on silicon.**
- The vendor DT manages that port's role through a USB Type-C port controller
  (FUSB302-class, on I2C). We have no driver for it. The header I2C stack
  (`i2c_rk3588.rs`, `hw_bus`) exists but its policy closes kernel buses; the
  Type-C controller is a kernel-owned device and gets its own fixed access, not
  the operator bus table.
- Auth: `rbac::UserRegistry` (PBKDF2 passwords), `auth::mfa` (TOTP,
  HMAC-SHA256), `auth::session` (SessionToken, peer binding), `auth::step_up`
  (5-minute step-up grants). The local console today has no per-user
  sign-in; a new local transport is needed (see Sign-in). These parts are
  unpopulated: `UserRegistry` is RAM-only, keyed by `u32` id with no
  username, and nothing calls `register()`; `step_up::enroll()` is called
  only from tests; the console has no user/enrolment verbs. Section 0 builds
  what is missing.
- EFS2 under the default per-boot random FS key does not persist across
  reboot; the user store (like recordings) needs the provisioned-key strategy
  (`NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac`). A device without
  it refuses `user add` and says why.
- Audit: `AuditAction` ends at `HwBusAccess = 34`; this adds the next code.
- Recordings are ordinary EFS2 files under `/rec/` (`cli.rs`
  `handle_rec_command`). There is no export step today.
- Crypto: `crypto.rs` has AES-256-GCM (RustCrypto); no ZIP or AES-CTR
  container code exists. The crypto module is not FIPS 140-validated
  (`docs/compliance/CRYPTO_MODULE_STATEMENT.md`).
- QEMU `virt` cannot act as a USB device to the host, so the device-side
  driver can only be verified on the board. Everything above the driver must
  be testable without it.
- Kernel conventions apply: `no_std`, pure logic in host-testable leaf
  modules, feature-gated, audited configuration changes, dense dated comments.

## Approaches

1. **MTP device (chosen).** File browser experience the user asked for;
   Windows-native; the PC requests one object at a time, so the board keeps
   read-only enforcement, folder scoping and per-file audit. Costs: sign-in
   must happen on the device; macOS needs a helper app; new device-mode
   driver and protocol module.
2. **USB network gadget + HTTPS download page.** Sign-in and MFA at the PC,
   TLS end to end, reuses the TLS and auth stacks, every OS driverless. Not
   storage-like, and it exposes a network service on the cable. Not chosen;
   it shares the device-mode driver and role-switch work, so it stays a cheap
   later addition.
3. **USB mass storage of a read-only FAT export image.** Works everywhere,
   but a block device hides which file is read — no per-file audit, no
   revocation mid-session. Ruled out on the HIPAA audit requirement.

The user picked approach 1 on 2026-11-15.

## Design

### Components

| Part | Kind | Role |
| --- | --- | --- |
| `drivers/typec_fusb302.rs` | driver | Reads CC state; reports "attached to a host (we are sink/UFP)" vs "device attached (we are source/DFP)" vs nothing. |
| `kernel/usb_role.rs` | pure leaf + thin glue | Role state machine. The only code allowed to switch VBUS on. |
| `drivers/usb_dwc3_gadget.rs` | driver | DWC3 device mode: event buffer, EP0 control, one bulk IN, one bulk OUT, one interrupt IN; USB 2.0 HS. |
| `kernel/mtp_proto.rs` | pure leaf | PTP/MTP container codec and the read-only operation state machine. No I/O. |
| `kernel/usb_export.rs` | service | Owns the export session: auth gate, folder view, object table, streaming reads, timeouts, audit. |
| `kernel/zip_aes.rs` | pure leaf | Streams one file as a WinZip AE-2 AES-256 ZIP entry with a known-in-advance size. |
| NXUI window + console verbs | UI | Sign-in, "sharing" status, stop button; headless console equivalent. |
| `kernel/user_store.rs` (+ pure codec leaf) | service | Persisted users: username → id, role, PBKDF2 hash, sealed TOTP secret, lockout state; loads into `UserRegistry` at boot. |

### 0. Device user management

- Store: `/etc/agentic/users.db`-style kernel-written file (exact path left
  to the builder; kernel-written only, like `fs_acl.conf`). Records:
  username (ASCII, ≤ 32 chars, unique), `u32` id, role, PBKDF2 hash + salt
  (as `UserRegistry::register` already derives), TOTP secret sealed through
  `keystore`, failed-attempt / lockout counters. A pure codec leaf with host
  tests; the file is versioned and integrity-checked.
- Loaded into `rbac::UserRegistry` and the `step_up` enrolments at boot.
- Console verbs (Admin + password + code per invocation, CLI-history
  excluded, every change an audited CONFIG_CHANGE row):
  `user add <name> <role>`, `user remove <name>`, `user list`,
  `user reset-password <name>`, `user reset-mfa <name>`.
- First user (bootstrap): when the store is empty, `user add` is allowed
  once without existing credentials, at the local console only, and only for
  role `Admin`; it is audited as `bootstrap`. After that the normal rule
  applies.
- Enrolment: `user add` / `reset-mfa` generates the TOTP secret and shows an
  `otpauth://` QR code (`barcode.rs`, `algorithm=SHA256`) on the screen, or
  the base32 secret on a headless console, then requires one valid code
  before the account is active.
- Lockout: reuse `step_up`'s failure counter and lockout; an Admin unlocks
  with `user reset-mfa`.

Feature `usb-mtp` (default off; added to the 5B bundle only when board-verified)
gates all of it. Without the feature, boot behaves exactly as today.

### 1. Power-safe role switching (first, before anything else)

- New rule: VBUS on OTG0 is switched on only by `usb_role` and only in the
  `Host` role. `main.rs` stops calling `enable_otg_vbus` directly under
  `usb-mtp`; without the feature the current call stays.
- Role decision from the Type-C controller's CC reading:
  - Rp seen on CC (a PC is the source) → `Device` role: VBUS stays off,
    DWC3 OTG0 goes to device mode.
  - Rd seen (a peripheral) → `Host` role: VBUS on, xHCI as today.
  - Controller absent / unreadable / I2C error → `Host` role with today's
    behavior. MTP is unavailable and says why; nothing is worse than today.
- Host use of the port (e.g. a UVC/HDMI capture dongle) keeps working while
  sharing is enabled: the role follows what is plugged in (designer's call).
- If the schematic shows OTG0 is not the 5B's USB-C data port (the
  `usb_dwc3.rs` comment says "rear Type-A", the VBUS rail is named
  `vbus_typec`), use whichever DWC3 instance is wired to the USB-C data
  port; if none can act as a device, the feature does not ship on the 5B and
  the builder reports back before going further.
- If the controller reports a host attach while VBUS is on, VBUS is switched
  off first, then the role changes.
- `usb_role` is a pure state machine (inputs: CC state, feature enabled,
  sharing enabled; output: role, VBUS on/off) covered by host tests,
  including every illegal transition.

### 2. DWC3 device-mode driver

- USB 2.0 High-Speed only (`DCFG` speed = HS) for v1.
- Standard enumeration on EP0: device, configuration, interface, endpoint,
  string descriptors; `SET_ADDRESS`, `SET_CONFIGURATION`.
- One interface: class 0x06 (Still Image), subclass 0x01, protocol 0x01, the
  string "MTP", and the Microsoft OS descriptor (`MSFT100` string +
  extended compat ID "MTP") so Windows binds its MTP driver with no install.
- Endpoints: bulk OUT (commands), bulk IN (data/responses), interrupt IN
  (events, may stay idle in v1).
- Disconnect / USB reset / VBUS loss is reported to `usb_export`, which ends
  the session.
- Register offsets cite the Synopsys DWC3 databook and the RK3588 TRM, as in
  the host driver.

### 3. MTP protocol (pure, read-only)

Supported operations:

`GetDeviceInfo`, `OpenSession`, `CloseSession`, `GetStorageIDs`,
`GetStorageInfo`, `GetNumObjects`, `GetObjectHandles`, `GetObjectInfo`,
`GetObject`, `GetPartialObject`, `GetDevicePropDesc`/`GetDevicePropValue` for
the friendly name, plus the MTP object-property ops Windows needs to list
files (`GetObjectPropsSupported`, `GetObjectPropDesc`,
`GetObjectPropValue`, `GetObjectPropList`).

Every other operation, and specifically `SendObjectInfo`, `SendObject`,
`DeleteObject`, `MoveObject`, `CopyObject`, `SetObjectPropValue`,
`FormatStore`, answers `Operation_Not_Supported`. The storage is reported
with access capability "read-only without deletion".

`mtp_proto` takes byte containers in and produces byte containers out plus
"read N bytes of object H at offset O" requests; it never touches the FS.
Host tests cover the codec, every op, malformed containers, and that every
write op is refused. It is also a fuzz target (added to `fuzz/`).

### 4. Export folder

- MTP exposes one storage, "Recordings", backed by `/export/` on EFS2. It is
  a flat folder in v1 (subfolders shown as folders, read-only).
- Recordings get there by an explicit on-device action: console
  `rec export <name>` (copies `/rec/<name>` into `/export/`, audited) and
  the equivalent in the recordings UI. `rec unexport <name>` removes it.
  This keeps "what may leave the device" a deliberate step, separate from
  "what is recorded".
- `/export` is added to the FS ACL defaults as operator-writable; the PC
  never writes it.
- The object table is built at session start and refreshed on each
  `GetObjectHandles`; a file removed mid-session returns
  `Invalid_ObjectHandle`.

### 5. Sign-in and session

- **Screen boards:** plugging in a PC (Device role attaches) opens an NXUI
  sign-in window: username, password, 6-digit authenticator code. Until it
  succeeds the board enumerates but reports zero storages, so the PC shows an
  empty device and no file metadata leaks.
- **Headless:** console `usb share start <user>` prompts for password and
  code (excluded from CLI history like `wifi configure`).
- Checks: registered user, password (PBKDF2), TOTP with replay protection,
  role is `Clinician` or `Admin` (and holds `ExportPatientData`), lockout
  respected.
- On success a `SessionToken` is minted, peer-bound to a new
  `PEER_BINDING_LOCAL_USB` domain (mirrors `PEER_BINDING_LOCAL_SYSCALL`), and
  `usb_export` begins reporting the storage (a `StoreAdded` event, or the
  next `GetStorageIDs`).
- Session ends on: cable unplug / USB reset, 10 minutes idle, 60 minutes
  total, Stop on screen or `usb share stop`. (No screen-lock mechanism
  exists in the kernel today; building one is out of scope — designer's
  call.) End = storage removed, token revoked, audit row.
- **Trusted time is a prerequisite** (designer's call): TOTP needs Unix time
  (`step_up` refuses when `wallclock::now_unix_secs()` is `None`). The 5B has
  the HYM8563 RTC (`drivers/rtc_hym8563.rs`) plus NTP. With no trusted time,
  sign-in is refused and the window/console says "set the clock first"; no
  fallback factor.
- **Privileged console verbs** (`usb share enable|disable`, `usb export mode`,
  `rec export|unexport`) prompt for username + password + code per
  invocation and record that user as the actor (designer's call: no general
  console login in this project; the per-verb prompt reuses the same
  sign-in check as the USB session).
- The screen shows who is signed in, a live file/byte counter, and Stop for
  the whole session.

### 6. Encryption of exported files

- **Default (`encrypted`):** each file is delivered as `<name>.zip`, a
  single-entry WinZip AE-2 AES-256 ZIP (AES-CTR + HMAC-SHA1, PBKDF2 key
  derivation, per-file random salt). It opens in 7-Zip, WinZip, Keka and The
  Unarchiver. The passphrase is random per session (at least 128 bits of
  entropy, shown as groups of easy-to-type characters) and is displayed only
  on the device screen (or console) when the session starts. It is never
  stored, never logged and never sent over USB. The package is produced
  while streaming: its size is computable from the file size, so
  `GetObjectInfo` reports the exact size and `GetPartialObject` maps to
  CTR offsets. No encrypted or plaintext copy is written to the device.
- **Plain (`plain`):** files are served as-is. Turning this on is
  `usb export mode plain`, which needs `Admin` + a fresh step-up MFA grant,
  writes an `agentic`-style CONFIG_CHANGE audit row that records the
  attestation text ("site workstations are full-disk encrypted"), and shows a
  persistent "plain export" badge in the sign-in window.
- Mode is a persisted site setting, default `encrypted`.

### 7. Audit

New `AuditAction::UsbExport = 35` with these sub-events: `session_start`
(user, role, mode), `session_denied` (user, reason), `object_read`
(user, path, sha256 of the plaintext, bytes delivered, offset/partial flag,
outcome — the sha256 is computed once by `rec export` and stored next to the
exported file, so streaming never re-reads the whole file; designer's call), `session_end` (reason, files, bytes). Hash-chained via the existing
`audit` path, so `audit verify` covers them. Partial reads of one object in a
session are folded into one row per object with total bytes, to keep the
chain bounded.

### 8. Operator surface

- Console: `usb share status|start <user>|stop`, `usb export mode
  [encrypted|plain]`, `rec export|unexport <name>`.
- Runtime enable: `usb share enable|disable` (Admin + step-up, audited);
  default disabled. Disabled = the port stays in Host role exactly as today.
- HANDBOOK section "Copying recordings to a PC", incl. the customer's
  obligations (BAA, workstation encryption when using plain mode, where files
  may be stored) and the macOS helper-app note.
- Compliance: UCF entries for the new data flow (HIPAA §164.312(a)(1),
  (a)(2)(iii), (a)(2)(iv), (b), (c)(1), (d), (e)(1); HITECH breach safe
  harbor), risk register entries for VBUS back-drive and PHI exfiltration,
  threat-model update for the new USB attack surface.

### Testing

- Host tests: `usb_role` (every transition, VBUS never on outside Host),
  `mtp_proto` (codec, every op, write refusal, malformed input), `zip_aes`
  (output decrypts with a reference implementation — Python `pyzipper` in a
  test tool, bit-exact fixtures committed), the session timeout/auth logic.
- Fuzz target for the MTP container parser.
- QEMU: an in-kernel loopback transport (`usb share selftest`) replays a
  scripted MTP conversation (sign-in denied → empty storage; sign-in OK →
  list → GetObject → write op refused → session end) and checks the audit rows.
  New `make test-usb-mtp` scenario in `tools/qemu_harness`.
- Board (manual, recorded): VBUS measured off with a PC attached before any
  data test; Windows 11 Explorer copy; Linux `mtp-files`/`mtp-getfile`;
  7-Zip opens the package with the on-screen passphrase; unplug mid-transfer
  ends the session; audit rows present and `audit verify` passes.

### Delivery order

0. User store + `user` verbs + enrolment (QEMU-testable, no USB needed; can
   run in parallel with 1-3).
1. Role switching + Type-C controller, VBUS safety (board-verified with a
   meter before step 2 runs on silicon).
2. DWC3 device mode: enumeration visible on a PC (`lsusb`, Device Manager).
3. `mtp_proto` + loopback transport + QEMU test (can run in parallel with 1-2).
4. `usb_export`: export folder, sign-in, audit, plain mode.
5. `zip_aes` encrypted streaming, made the default.
6. NXUI window, HANDBOOK, compliance docs.

## Left to the builder

- Exact Type-C controller part, I2C bus/address and interrupt pin on the 5B,
  from the schematic / vendor DT.
- DWC3 device-mode register programming details (event buffer size, TRB
  layout), following the databook.
- The set of MTP object properties Windows actually queries (verify against
  Windows 11, trim to what it needs).
- Passphrase alphabet and grouping.
- Idle/maximum timeouts as constants (10/60 minutes proposed).

## Open items for the compliance officer (not blocking the build)

- Whether AES-256 from a non-FIPS-validated module satisfies the HHS
  "consistent with NIST SP 800-111" safe-harbor wording for this customer, or
  whether the plain-mode-on-encrypted-workstations path is the primary one.
- Whether ZIP AE-2's PBKDF2-SHA1 key derivation is acceptable given the
  high-entropy random passphrase.
- The plain-mode attestation wording.

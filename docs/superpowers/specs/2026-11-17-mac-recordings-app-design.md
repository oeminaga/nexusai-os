# NexusAI Recordings for macOS — design (2026-11-17)

Status: draft, awaiting approval. Builds on the USB MTP recording export
(spec `2026-11-15-usb-mtp-recording-export-design.md`, plans 1-3 on main).

## Why

macOS has no built-in MTP support: Finder never shows the board, and Image
Capture ignores `.zip` files. The board's encrypted exports (WinZip AE-2,
AES-256) also fail in the Mac's Archive Utility and `unzip`. Today a Mac user
needs two third-party apps (OpenMTP + Keka). Clinicians on Macs need one
double-clickable app that shows the board's recordings, copies them, and
unlocks them with the passphrase the board shows.

## Goals

- A native macOS app, `NexusAI Recordings.app`, in SwiftUI. No Homebrew,
  Python or libusb on the user's Mac.
- Detect the board on USB (VID:PID `1209:0001`, interface class 6/1/1),
  list the files in its storage, copy the selected ones to a folder the user
  picks.
- Ask once per session for the passphrase, decrypt each `.zip` to the plain
  file, verify the AE-2 HMAC and password check value, and show the file's
  sha256 so it can be compared with `rec exported` on the board.
- Keep the board read-only from the Mac: the app sends only read operations.

## Non-goals

- Writing, deleting or renaming anything on the board (the board refuses
  them anyway).
- Signing in from the Mac. Sign-in stays on the board (HIPAA unique user,
  spec §4).
- Windows/Linux (Explorer and gvfs already work there).
- Generic MTP devices (phones, cameras). Only the NexusAI ID is matched.

## Anti-goals

- Leaving an unlocked copy somewhere the user did not choose: no temp files
  of decrypted content outside the destination folder, a partial plain file
  is deleted if the HMAC fails or the copy is cut off.
- Keeping the passphrase: memory only, cleared when the session ends, the
  board disconnects, or the app quits. Never written to disk, logs or the
  keychain.
- Writing out a file whose HMAC does not verify.

## Approaches (decided 2026-11-17)

1. **Native Swift app — chosen.** IOUSBHost talks to the board directly;
   CryptoKit/CommonCrypto handle PBKDF2, AES-CTR and HMAC. Clinician-friendly,
   no dependencies.
2. Tab in the Electron Imager (`desktop/`) — rejected: needs Python + Homebrew
   libusb on every Mac.
3. Python command-line tool — rejected: not usable by clinicians.

Also decided: the app copies AND unlocks (no Keka needed).

## How

- **Location:** `desktop/macos-recordings/`, a Swift package (macOS 13+,
  Swift 6). Library target `NexusMTP` (pure, unit-tested) + executable target
  `NexusAIRecordings` (SwiftUI). `make mac-recordings-app` builds the release
  binary and assembles `dist/NexusAI Recordings.app` (Info.plist, icon,
  ad-hoc `codesign -s -`). No Xcode project; Command Line Tools suffice.
- **USB transport:** `IOUSBHostDevice` / `IOUSBHostInterface` opened with
  `deviceSeize`, so the app takes the interface from macOS's `ptpcamerad`
  (Image Capture's daemon, which claims still-image devices on plug-in). Bulk
  OUT/IN + interrupt IN pipes; class request 0x64 Cancel on user cancel,
  0x66 Device Reset after a stall. Hot-plug through an IOKit matching
  notification on VID/PID.
- **MTP client (pure, `NexusMTP`):** container encode/decode (command, data,
  response, event; 12-byte header), a session state machine for
  `OpenSession`, `GetStorageIDs`, `GetStorageInfo`, `GetObjectHandles`,
  `GetObjectInfo`, `GetPartialObject` (1 MiB chunks, so a cut cable loses at
  most one chunk and progress is exact), `CloseSession`. Events
  `StoreAdded`/`StoreRemoved` refresh the list: the board shows no storage
  until someone signs in on it, so the app shows "Sign in on the board" until
  `StoreAdded` arrives.
- **AE-2 reader (pure):** parse the one-entry archive the board makes (local
  header, 0x9901 extra field, salt + verifier, stored ciphertext, 10-byte
  HMAC, central directory, EOCD); PBKDF2-HMAC-SHA1, 1000 iterations, 66-byte
  output → AES key, HMAC key, verifier. A wrong passphrase fails on the
  verifier before any data is written. Streaming: decrypt each chunk as it
  arrives and write it to `<dest>/<name>.partial`, then rename it to the final
  name after the HMAC passes. Plain-mode exports (no `.zip`) copy straight
  through.
- **UI:** one window. A status line (no board / sign in on the board /
  connected as the board's friendly name), a file list (name, size, date)
  with checkboxes, "Copy to…" (folder picker), a passphrase sheet on the first
  encrypted copy, per-file progress, and a result list (OK + sha256, or the
  reason: wrong passphrase, integrity check failed, unplugged).
- **Tests:** Swift Testing in `NexusMTP`:
  - decrypting the kernel's own fixture (`tests/fixtures/zip_aes/`, already
    verified by pyzipper) gives the expected plaintext and sha256;
  - wrong passphrase → `.wrongPassphrase`, a flipped ciphertext byte →
    `.integrityFailed` and no output file;
  - container codec round-trips against byte vectors built from
    `src/kernel/mtp_proto.rs` tests;
  - the session machine drives a scripted fake transport: list, chunked
    copy, unplug mid-copy (removes the `.partial` file), StoreRemoved.
  `make test-mac-recordings` runs `swift test`. The real-USB path is
  board-verified: a step in G3 (`docs/evidence/board/...-usb-mtp-g3.md`)
  replaces the OpenMTP step.
- **Docs:** HANDBOOK "Copying recordings to a PC" gets one macOS line
  pointing at the app; `desktop/macos-recordings/README.md` covers build,
  run and distribution.

## Constraints

- Swift 6 strict concurrency; macOS 13 minimum (IOUSBHost `deviceSeize` is
  available there).
- An ad-hoc-signed app runs on the build Mac. **Handing it to clinicians
  needs a Developer ID certificate and notarization** (the user's Apple
  account, not automated here); without it Gatekeeper blocks the app on
  other Macs. The README documents the `codesign` + `notarytool` steps.
- If a sandboxed build is ever wanted it needs the
  `com.apple.security.device.usb` entitlement; v1 is not sandboxed.

## Left to the builder

App icon, exact layout and wording, file-date formatting, how retries look.

## Risks

- `ptpcamerad` re-claims the device between operations on some macOS
  versions. Mitigation: open with `deviceSeize` and keep the interface open
  for the whole session. Unverifiable until the board's gadget build runs
  (G2/G3).
- The real USB path cannot be tested in CI; only the pure library is.

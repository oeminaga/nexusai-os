# NexusAI Recordings for macOS

A small Mac app that copies recordings exported by a NexusAI board over USB
and unlocks the encrypted ones. macOS has no built-in MTP support (Finder
never shows the board), and Archive Utility cannot open the board's AES-256
zips, so without this app a Mac user needs OpenMTP and Keka.

Note: since 2026-11-21 the board's default USB transport is a read-only USB
drive (`msc`), which Finder shows, so this app is not needed for copying
there (board gate G4 for the drive is still pending). The app works with the
MTP transport: `usb share transport mtp`.

Design: `docs/superpowers/specs/2026-11-17-mac-recordings-app-design.md`.

## Use

1. Open **NexusAI Recordings** and plug the board's USB-C port into the Mac.
2. Sign in on the board. The app shows "Sign in on the board to see
   recordings." until you do, then lists the files.
3. Select files and click **Copy to…**. For encrypted files, enter the
   passphrase the board shows. It unlocks every file in that session.
4. Pick a folder. Each file is saved there unlocked, and only after its
   integrity check passes. Each result shows the file's sha256. Compare it
   with `rec exported` on the board.

The passphrase stays in memory only. The app forgets it when the board ends
the session, when the board is unplugged, or when the app quits. The app
never writes anything to the board.

If the app says it could not open the board, quit Image Capture and Photos
and plug the board in again. macOS's photo service grabs camera-class USB
devices, and the app asks it to let go when it opens the board.

## Build

You need macOS 13 or later and the Xcode Command Line Tools. Xcode itself is
not required.

```bash
make test-mac-recordings   # unit tests (MTP codec, AE-2 decryptor, copy job)
make mac-recordings-app    # -> dist/NexusAI Recordings.app (ad-hoc signed)
```

Both targets use `swift build --build-system native`, because the default
build system fails to initialise without Xcode. The test target adds the
Command Line Tools' `Testing.framework` path.

## Distributing to other Macs

An ad-hoc-signed app runs only on the Mac that built it. Gatekeeper blocks
it everywhere else. Before you give the app to clinicians, sign it with a
Developer ID certificate and notarize it with your Apple developer account:

```bash
MAC_SIGN_IDENTITY="Developer ID Application: <Org> (<TEAMID>)" \
  make mac-recordings-app
ditto -c -k --keepParent "dist/NexusAI Recordings.app" dist/NexusAIRecordings.zip
xcrun notarytool submit dist/NexusAIRecordings.zip \
  --apple-id <id> --team-id <TEAMID> --password <app-specific-password> --wait
xcrun stapler staple "dist/NexusAI Recordings.app"
```

`make_app.sh` already signs with the hardened runtime (`--options runtime`),
which notarization requires. The app is not sandboxed. A sandboxed build
would need the `com.apple.security.device.usb` entitlement.

## Layout

- `Sources/NexusMTP/`: the pure, unit-tested core. It holds the container
  codec, datasets, the read-only `MTPSession`, the AE-2 decryptor, the
  verified `copyObject`, file naming and status text.
- `Sources/NexusAIRecordings/`: the IOUSBHost transport (opened with device
  seize), the hot-plug watcher and the SwiftUI window. This hardware glue is
  checked by board gate G3 step 10.
- `Tests/NexusMTPTests/`: Swift Testing, plus `FakeBoard`, which mirrors
  `src/kernel/mtp_proto.rs`. The test fixture `hello.zip` is the kernel's
  `tests/fixtures/zip_aes/hello.zip`, and a test keeps the two identical.

## Board-unverified

The USB path has not run against a real board yet. It needs an image built
with `NEXUSAI_USB_GADGET=1` (the Makefile default for the 5B LLM images since
2026-11-23), the MTP transport selected on the board, gates G1 and G2, and
then G3 step 10.

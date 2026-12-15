# USB MTP board gate G3 — end-to-end copy from a PC (pending, filled by the human)

Board: Orange Pi 5B. Image: `NEXUSAI_USB_GADGET=1 make image-orangepi-5b-mtp`, flashed from `.state/rk3588-boot/nexusai-5b-mtp-gadget.img`. Commit: ______  Date: ______  Operator: ______

Record each line. Do not mark a step Pass without having run it. Plan: `docs/superpowers/plans/2026-11-16-usb-mtp-board-transport.md`.

Requires G1 and G2 passed.

Transport (2026-11-21, read-only drive): the default transport is now `msc` (the USB stick), and settings written before it (v1) decode as `msc`, so an upgraded board switches to the drive too. Before G3, with the cable OUT (the change is refused while the gadget runs): `usb share transport mtp --by <admin> <pw> <code>`, then `usb share status` shows transport `mtp`. Set it back to `msc` after G3 (G4 runs on `msc`).

- [ ] 1. Measure VBUS with a PC attached and sharing enabled. Reading = the PC's 5 V, `usb role` shows `vbus off`.
  Result: ____ V  Notes:
- [ ] 2. Plug in a Windows 11 PC. The sign-in window opens on the board without a manual `usb share window`. Sign in and copy the passphrase.
  Result: ____  Notes:
- [ ] 3. Explorer shows "NexusAI Recordings" and its storage appears without a replug (StoreAdded). If it needs F5, note it.
  Result: ____  Notes:
- [ ] 4. Copy one `.zip` off and open it in 7-Zip with the passphrase. The content's sha256 equals `rec exported`.
  Result: ____  sha256:
- [ ] 5. Try to delete, rename and copy into the device from Explorer. All three are refused.
  Result: ____  Notes:
- [ ] 6. On Linux, run `mtp-files` and `mtp-getfile`, then `gio mount -l` / Files.
  Result: ____  Notes:
- [ ] 7. Pull the cable mid-transfer. The event log shows `session_end unplugged` with partial bytes. Replugging starts clean and asks for sign-in again. Note: the audited byte count may exceed what the PC received by up to one ~64 KiB chunk (read from the export and queued, but not delivered before the pull).
  Result: ____  Notes:
- [ ] 7b. Sign in BEFORE plugging in the PC (`usb share window`, or headless `usb share start --by ...`), then plug the PC in. The session survives enumeration: `usb share status` still shows the signed-in user, no `session_end unplugged` row appears, and Explorer shows the storage (regression for final-review Important 1).
  Result: ____  Notes:
- [ ] 8. Idle for 10 min. The session ends `idle` and Explorer loses the storage.
  Result: ____  Notes:
- [ ] 9. Run `audit verify`. It passes.
  Result: ____  Notes:
- [ ] 10. macOS 13+ with `NexusAI Recordings.app` (`make mac-recordings-app`): open the app, plug in. It shows "Sign in on the board to see recordings." Sign in on the board; the list appears without replugging. Copy one `.zip` with the passphrase; the saved file's sha256 equals `rec exported`. Image Capture did not keep the device (if the app reports it could not open the board, note it). Unplug mid-copy: the folder holds no partial file.
  Result: ____  macOS version:  Notes:

After G3 passes, a follow-on (not this plan) adds `usb-mtp` to the 5B bundle.

## Operator steps by host OS

- Windows: Explorer lists the device; no driver install.
- Linux: Files (gvfs), or `mtp-files` / `mtp-getfile`.
- macOS: `NexusAI Recordings.app` (copies and unlocks; no Keka needed). OpenMTP + Keka also work.
- Sign in on the board's window (opens on attach, or `usb share window`); closing the window ends the session. Open the `.zip` in 7-Zip or Keka with the on-screen passphrase.

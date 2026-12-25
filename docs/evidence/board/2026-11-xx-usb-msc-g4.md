# USB drive board gate G4 — read-only USB stick on Windows, macOS and Linux (pending, filled by the human)

Board: Orange Pi 5B. Image: `NEXUSAI_USB_GADGET=1 make image-orangepi-5b-mtp`, flashed from `.state/rk3588-boot/nexusai-5b-mtp-gadget.img`. Transport `msc` (default). Commit: ______  Date: ______  Operator: ______

Record each line. Do not mark a step Pass without having run it. Plan: `docs/superpowers/plans/2026-11-21-usb-readonly-drive.md`; spec: `docs/superpowers/specs/2026-11-21-usb-readonly-drive-design.md`.

Requires G1-G3 passed (role, VBUS, DWC3 device mode). Before starting: `usb share status` shows transport `msc`, `rec export` at least two recordings, one over 4 GiB if a plain-mode file of that size is available.

Windows and the MTP identity: MTP and mass storage share VID/PID and serial; mass storage presents bcdDevice 2.00 (MTP 1.00) so a PC that bound the MTP device enumerates the drive afresh. On a Windows PC that ran G3, record whether the drive appears at the first plug in `msc`, or only after Device Manager drops the old "NexusAI Recordings" (WPD) entry: ____

- [ ] 0. Encrypted mode (default), transport `msc`, at least one `rec export`: plug in, sign in from the board's window (not the console). The window goes from "Preparing files NN%" to "Sharing with the PC as <user>" with the window kept open the whole time, the drive appears, and the session does not end `prepare_timeout`. `log show` has `usb: drive ready`.
  Result: ____  Notes:
- [ ] 1. Windows 11: plug in, sign in on the board's window. A drive appears without a driver install, labelled read-only. "Preparing files NN%" counts up on the board and Explorer waits (no "format disk" prompt).
  Result: ____  Notes:
- [ ] 2. Windows 11: copy a file off. Its sha256 equals the line in `rec exported` (encrypted mode: open the `.zip` in 7-Zip with the passphrase, then hash the content).
  Result: ____  sha256:
- [ ] 3. Windows 11: try to write, delete and rename on the drive. All are refused (write protected). `chkdsk` does not report corruption.
  Result: ____  Notes:
- [ ] 4. macOS 13+: Finder shows the volume read-only without the Mac app. Copy a file; sha256 matches. `diskutil info` says the volume is read-only. Dragging a file in is refused.
  Result: ____  macOS version:  sha256:
- [ ] 5. Linux: `lsblk` shows a write-protected disk; mount it (`mount -o ro` and the desktop's automount); `sha256sum` of a copied file matches; `fsck.exfat -n /dev/sdX` is clean; `touch` fails.
  Result: ____  Kernel:  sha256:
- [ ] 6. Unplug mid-copy. The board logs `session_end unplugged`; replugging asks for sign-in again and the drive shows a new volume serial. The host holds no cached stale listing.
  Result: ____  Notes:
- [ ] 7. `rec export` / `rec unexport` / `usb share refresh` while plugged in. The drive disappears and returns with the new file list (new serial), never a changed listing under a mounted drive.
  Result: ____  Notes:
- [ ] 8. `usb export mode plain` + `usb export scope home` (Admin, plain mode). The drive shows only `rec`, `export`, `videos`, `var/medical`, `sandbox` — no `etc`, no `var/log`, no keys. Copy a recording from `rec/`; its sha256 matches `rec`'s content.
  Result: ____  Notes:
- [ ] 9. Under `home`, sign in as a Clinician. The drive shows only the released files.
  Result: ____  Notes:
- [ ] 10. A file over 4 GiB in plain mode copies completely and its sha256 matches (skip and note if none is available).
  Result: ____  Size:
- [ ] 11. Idle for 10 min. The session ends `idle` and the drive disappears.
  Result: ____  Notes:
- [ ] 12. Unplug the cable (the change is refused while the gadget runs), `usb share transport mtp --by <admin> ...`, replug: the MTP storage of G3 appears (fallback still works). Unplug again, set it back to `msc`, replug: the drive returns.
  Result: ____  Notes:
- [ ] 13. `audit verify` passes, and `USB_EXPORT` rows exist once per file per session (released rows cite the manifest sha256; home rows cite `home:<number>`, kind and size, never a path, since 2026-12-24).
  Result: ____  Notes:
- [ ] 14. `/var/log/console.log` (`log show`) after the run contains no recording names, sha256 values or passphrase from the selftests.
  Result: ____  Notes:

When G4 passes, mass storage is the documented way to copy; the MTP transport and the Mac app remain as the fallback.

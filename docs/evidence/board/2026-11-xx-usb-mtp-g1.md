# USB MTP board gate G1 — Type-C role switch and VBUS safety (pending, filled by the human)

Board: Orange Pi 5B. Image: `make image-orangepi-5b-mtp` (gadget build gate off: no NEXUSAI_USB_GADGET), flashed from `.state/rk3588-boot/nexusai-5b-mtp.img` (the target echoes the file it wrote; the gadget build is `nexusai-5b-mtp-gadget.img`). Commit: ______  Date: ______  Operator: ______

Record each line. Do not mark a step Pass without having run it. Plan: `docs/superpowers/plans/2026-11-16-usb-mtp-board-transport.md`.

The gadget must not be started on silicon until every step here passes.

- [ ] 1. Boot with nothing on the data port: `usb role` shows `controller fusb302 id 0x8?-0xB?`, `role idle vbus off`. If `absent`, stop and report: the port mapping assumption is wrong.
  Result: ____  Notes:
- [ ] 2. Meter on the data port's VBUS with nothing attached: < 0.5 V.
  Result: ____ V  Notes:
- [ ] 3. USB-C keyboard or Type-C-to-A adapter + stick: `role host vbus on` within 1 s; device works. Unplug: `role idle vbus off`.
  Result: ____  Notes:
- [ ] 4. Cable to a PC, sharing disabled: `role idle`, line `present`. Meter reads the PC's 5 V only. Repeat with `usb share enable`: `role device vbus off`. (Gadget not started: StartGadget is a no-op without the build flag.)
  Result: ____  Notes:

## Extra board-verify items

- [ ] FUSB302 register and bit constants in `src/drivers/fusb302_logic.rs` / `typec_fusb302.rs` match Linux `drivers/usb/typec/tcpm/fusb302_reg.h`.
  Result: ____  Notes:
- [ ] Try.SNK with a DRP laptop (sharing enabled): record how often the laptop ends as host (`role device`) over at least 10 plugs; `role host` on a laptop port means we powered it.
  Result: ____ / 10  Notes:
- [ ] UVC/HID stability on a mid-inference attach: attach and detach a device while an LLM inference or `agent synth warm` runs; keyboard, mouse and capture dongle stay alive (role-tick enumeration can run from `service_pump`).
  Result: ____  Notes:
- [ ] VBUS-off safety tick during long jobs (final-review Important 2): with a USB-C stick in the port (`role host vbus on`), start `llm open` (NPU staging) or a large `rec export` copy, pull the stick mid-job and plug a PC in its place. Meter: our 5 V is gone within ~1 s of the pull (the PC's own 5 V may then read); after the job, `usb role` shows `usb: vbus cut N time(s) by the safety tick` and the role settles (`idle`, or `device` with sharing enabled). The safety tick only switches VBUS off; it never powers the port.
  Result: ____  Notes:
- [ ] Long jobs that reach neither a pump nor a checkpoint (`agent synth warm` / `llm warmup` prefix prewarm): note how long a detach goes unseen (expected: until the job ends, plus the ~400-600 ms detach debounce).
  Result: ____  Notes:
- [ ] Try.SNK fast replug (final-review minor 1): sharing enabled, unplug a USB-C stick and replug it within ~0.5 s, five times. It comes back as `role host` every time (never `device`), and no sign-in window opens.
  Result: ____ / 5  Notes:

## `usb role` meanings (operator reference)

- `idle`: nothing attached, or sharing disabled; VBUS off.
- `host`: we power a peripheral (VBUS on).
- `device`: a PC is the host; board VBUS off; the gadget serves MTP when built with `NEXUSAI_USB_GADGET=1`.
- `blocked`: a peer already powers the line, so VBUS stays off.
- `degraded`: repeated FUSB302 read errors, so OTG0 stays unpowered until reboot (MTP unavailable).
- `fallback`: no Type-C chip found at boot; VBUS on as before (MTP unavailable).
- A DRP laptop may pick the host side; replug.

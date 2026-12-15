# USB MTP board gate G2 — DWC3 gadget enumeration (pending, filled by the human)

Board: Orange Pi 5B. Image: `NEXUSAI_USB_GADGET=1 make image-orangepi-5b-mtp`, flashed from `.state/rk3588-boot/nexusai-5b-mtp-gadget.img`. Commit: ______  Date: ______  Operator: ______

Record each line. Do not mark a step Pass without having run it. Plan: `docs/superpowers/plans/2026-11-16-usb-mtp-board-transport.md`.

Requires G1 passed. `usb share enable`, cable to a Linux PC.

- [ ] 1. `lsusb` shows `1209:0001 NexusAI NexusAI Recordings`.
  Result: ____  Notes:
- [ ] 2. `lsusb -v` shows interface 6/1/1 and endpoints 0x01 / 0x81 / 0x82.
  Result: ____  Notes:
- [ ] 3. Repeat with `usb share window` open on the board's screen: the device still enumerates.
  Result: ____  Notes:
- [ ] 4. Windows Device Manager lists it under Portable Devices with no driver install.
  Result: ____  Notes:

After G2 passes, remove the `NEXUSAI_USB_GADGET` gate in a follow-up commit.

## BOARD-VERIFY items in `src/drivers/usb_dwc3_gadget.rs` (grep `BOARD-VERIFY`)

- [ ] ENDTRANSFER: current Linux waits for the EndTransfer command-complete; here CMDACT plus 100 us is spun. No "start transfer failed" after a cancel or clear-halt.
  Result: ____  Notes:
- [ ] XferComplete: with XFER_COMPLETE_EN and XFER_IN_PROGRESS_EN both set, an LST|IOC TRB posts exactly one XferComplete. Watch `usb role` setups/errors and the first GetDeviceInfo round trip.
  Result: ____  Notes:
- [ ] Transfer resources: DEPSTARTCFG(2) at SetConfiguration (databook flow). A STARTTRANSFER status 1 (no resource) on phys 2/3/5 after SET_CONFIGURATION points here.
  Result: ____  Notes:
- [ ] Cancel: Windows / libmtp cancel mid-GetObject; the in-flight chunk (<= 64 KiB) completes and the host resynchronises.
  Result: ____  Notes:
- [ ] DCFG.NUMP and LPM_CAP left at reset values (Linux derives NUMP from the RX FIFO size); check throughput and no stalls.
  Result: ____  Notes:
- [ ] u2phy0 bvalid override (GRF 0xFD5D0000, 0x0008[1:0] and 0x0010[3:2], from the vendor inno-usb2 source): D+ pull-up appears and the PC enumerates.
  Result: ____  Notes:

## Identity note

`1209:0001` is a pid.codes test ID; a production VID/PID is an open item. The serial is the placeholder `0000000000000000`.

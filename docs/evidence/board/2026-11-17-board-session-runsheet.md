# Orange Pi 5B board session — run sheet (written 2026-11-17 against origin/main e563d08b; not yet run)

Record results in the gate files under `docs/evidence/board/` (G1/G2/G3);
this sheet only orders the work and gives the exact commands.

Needs: a meter on the USB-C data port's VBUS, a USB-C stick or keyboard,
a Linux PC, a Windows 11 PC, a Mac with macOS 13 or later, and Ethernet
(for `time sync`).

## Card 1: USB role switch only (G1)

```sh
make image-orangepi-5b-mtp          # writes .state/rk3588-boot/nexusai-5b-mtp.img
```

The gadget is gated off in this image, so it can't enumerate yet. Do not
build the gadget image until G1 steps 1-4 pass.

First-boot setup (also needed for cards 2 and 3; users persist across
reboots on this image):

```sh
time sync                                   # or: time set 2026-11-17T20:00:00Z CONFIRM
user add admin1 admin <pw>                  # first admin: local console, no --by
user confirm admin1 <pw> <totp-code>
usb role                                    # G1.1: controller fusb302 id 0x8?-0xB?, role idle vbus off
```

- G1.1-G1.3: `usb role` after each plug/unplug; meter < 0.5 V with nothing attached.
- G1.4: PC cable, then `usb share enable --by admin1 <pw> <code>` and `usb role` → `role device vbus off`.
- G1 extras: FUSB302 constants vs Linux `fusb302_reg.h`; Try.SNK 10 plugs; fast replug 5x.
  The extras that need `llm open` / `agent synth warm` can't run on this
  image (it has no LLM). Mark them "not run (no LLM on mtp image)".

**Stop if** `usb role` says `absent` (the port mapping is wrong), or the
meter shows our 5 V with nothing attached.

## Card 2: gadget image (G2, then G3)

```sh
NEXUSAI_USB_GADGET=1 make image-orangepi-5b-mtp   # .state/rk3588-boot/nexusai-5b-mtp-gadget.img
make mac-recordings-app                           # on the Mac, for G3.10
```

G2 (Linux PC):

```sh
usb share enable --by admin1 <pw> <code>
# on the PC:
lsusb | grep 1209:0001                  # NexusAI NexusAI Recordings
lsusb -v -d 1209:0001 | grep -E "bInterface(Class|SubClass|Protocol)|bEndpointAddress"
```

Then repeat with `usb share window` open (G2.3), and check Windows Device
Manager → Portable Devices (G2.4). If the PC never enumerates, record it
against the u2phy0 bvalid override item (D+ pull-up) first.

G3 setup: put a test file in /rec and release it.

```sh
write /rec/g3-test.txt NexusAI G3 board test
rec export g3-test.txt --by admin1 <pw> <code>
rec exported                            # note the sha256: every PC copy must match it
```

- G3.1-G3.9 as written in the G3 file: Windows (7-Zip), Linux
  (`mtp-files`, `mtp-getfile`), mid-transfer pull, sign in before plugging
  in (7b), 10-minute idle, `audit verify`.
- G3.10 (Mac): open NexusAI Recordings.app, plug in. It should show "Sign in
  on the board to see recordings." Sign in on the board; the list appears
  with no replug. Copy `g3-test.txt.zip` with the passphrase, then on the
  Mac run `shasum -a 256 <saved file>`. It must match `rec exported`.
  Unplug mid-copy: no `.partial` file is left behind. If the app says it
  couldn't open the board, note it; Image Capture or ptpcamerad probably
  kept the device.

## Card 3: LLM image (allocator fix + bad boot-load check)

```sh
make image-orangepi-5b-full        # dense primary + planner, OLMoE in slot 2
```

Right after boot, before anything else:

```sh
llm verify resident               # CRC of the resident primary and planner
llm status                        # note the "staging ... free" line and "disk mode=... errors= downshifts="
llm infer 10 hello                # coherent answer? any echo of the prompt = a bad boot
```

If the boot is bad (garbage or echo), run `llm verify disk` and `llm verify`
BEFORE any re-open, and copy the boot-log `llm: disk mode=...` line.

Model-switch run for the allocator fix. Before the fix, this sequence latched
the NPU onto the CPU:

```sh
llm model list                    # note the dense slot number (D)
llm unload
llm model select 2 && llm open selected      # MoE (retry once on manifest-read-failed)
llm infer 10 hello
llm unload
llm model select D && llm open selected      # dense again
llm status                        # PASS: no "weight-staging OOM - NPU matvec latched" line
llm infer 10 hello                # around 7 tok/s on the NPU, not around 4.6
```

Repeat the dense → MoE → dense cycle twice more. Before the fix it failed by
the third switch. If the latch line does appear, record `llm status`
"staging ... free". That's real exhaustion, not the allocator.

## Not on this sheet

Decode speed (sclk_dsu, 4-row SDOT kernel `npu pool kernel selftest|x4`,
NPU clock pokes): those commits sit on the other session's unmerged branch
`feat/decode-phase0-bench` (worktree `~/OS-decode-phase0`), which that
session is board-testing. Flash from there, not from main.

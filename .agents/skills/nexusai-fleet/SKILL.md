---
name: nexusai-fleet
description: Set up and manage NexusAI OS devices for a site or a product - choose the startup app and keep it running, write an app.profile, build a branded vendor image, write, check and sign device management profiles (nxmdm), lock a console, set which Bluetooth sensors a device may use, and read device reports. Use for kiosk or bedside devices, "start this app at boot", "restart it when it crashes", "manage many devices" and vendor images.
---

# Managing NexusAI OS devices

Work in the NexusAI OS repository root. To write the app itself use
`.agents/skills/nexusai-app/SKILL.md`.

## Pick the tool

| Need | Use | Reference |
| --- | --- | --- |
| What happens when an app closes, crashes or hangs; keep its state | `app.profile` beside `main.py` | `docs/development/app-profile.md`, `docs/python_api/app.md` |
| Start an app at boot on one device | `startup set <app>` at its console (Admin) | `docs/development/mdm.md` |
| The same, built into the card | `make flash STARTUP_APP=<app>` | `docs/development/app-profile.md` |
| An image with your name, logo, apps and models | `vendor.yaml` | `docs/deployment/VENDOR_IMAGES.md` |
| Startup app, required apps, restart or lock from afar | management profile (`nxmdm 2`) | `docs/development/mdm.md` |
| Which Bluetooth sensors staff may pair without an Admin | `bluetooth` lines in a management profile | `docs/development/mdm.md`, section "Bluetooth" |

Read the reference before writing a file. Never invent a line or a setting:
the checkers refuse what they do not know.

## app.profile

```bash
node tools/vscode-nexusai/src/cli.js new-app-profile --name door-alert
node tools/vscode-nexusai/src/cli.js check-app --name door-alert
```

- Several mains side by side: `add-app-main --name door-alert --module logger
  --on-end restart` adds the line and the file. They take turns on one core;
  `main.py` runs first and must end.
- It gives an app no rights and does not make it the startup app. The restart
  rules apply only to the startup app.
- With `on-hang`, call `alive()` where the real work is done, not in a timer of
  its own.
- A restored value is an old value: show `old.when` with it, never as live.
- `state disk` needs an Admin's `app state allow` at the device after every
  change of the code. No image can allow it.
- In a signed app the signature covers this file: sign again after a change.

## Vendor image

```bash
make vendor-new VENDOR=my-product
make vendor-check VENDOR=my-product/vendor.yaml
make vendor-image VENDOR=my-product/vendor.yaml
```

Building takes long and needs the board tools; run `vendor-check` first. The
Wi-Fi password is stored readable in the image. Check the licence of every
model in it.

## Management profile

```bash
python3 tools/nxmdm.py new --device ward3-bed2 --seq 5 --days 30 \
  --startup keep:door-alert --require door-alert --out bed2.conf
python3 tools/nxmdm.py check bed2.conf
python3 tools/nxmdm.py sign bed2.conf --key /path/to/mgmt.pem --mldsa-key /path/to/mgmt-pq.pem
```

- **A device applies a profile on its signature alone**, without a sign-in.
  Signing and delivering are the user's acts: run them only on request, name
  the devices and what will change, and pass keys by path.
- `seq` rises with every profile, and command ids are never used twice. Ask for
  the last ones or read them from the device's report.
- A profile for every device (`--device '*'`) carries no commands and no lock.
- `reboot` waits for a person unless the device is clearly idle. That is no
  proof that no patient depends on it: say so before adding the command.
- Before `--lock on`, go through the list under "Lock" in the guide (an Admin
  account, a clock that sets itself). The lock does not protect the data on a
  stolen device. There is no `wipe`.
- The image needs `DEVICE_ID` and the site's public management keys.

### Bluetooth lines

```bash
python3 tools/nxmdm.py new --device ward3-bed2 --seq 6 --days 30 \
  --bluetooth on --bluetooth-level high --bluetooth-allow aa:bb:cc:dd:ee:ff \
  --out bed2.conf
```

- The lines are one block: a profile with any of them replaces all of them, and
  a profile without them leaves the policy as it is. Not in a profile for every
  device.
- Read the table of levels in the guide before choosing one. At `high` an
  unlisted sensor is refused for an Admin too, and a sensor without display or
  keypad cannot be paired at all. `basic` pairs without the six-digit code,
  which is the only proof that the sensor is the one in the person's hand.
- An address can be faked, and staff who pair a listed sensor are not named in
  the audit row. Say both when the user relies on the list.
- A sensor in use under an open app is not cut off by a new policy. To enforce
  at once the profile also needs a `reboot` command.
- Under a policy an app and the agent count as staff: they cannot switch the
  radio, forget a pairing or pair an unlisted sensor.
- Order: update the certificate service, then the devices, then publish. An
  older image refuses the whole profile (MD03).

`make test-bt-policy` runs it in QEMU with a simulated sensor. No board run yet.

### Wi-Fi

A network a person joins at the console is saved and joined at every boot;
`wifi forget` removes it. An app saves one only with `save=True` and the right
`wifi`. The file holds the password. No profile line sets Wi-Fi; a vendor image
can bake one network, readable in the image.

Reports: `python3 tools/nxmdm.py fleet <file> --identity <key> --known-hosts <file>`
prints one table for all devices; add `--push <profile>` only when the user
asked for the delivery.

## Test

`make test-app-profile`, `make test-vendor-image`, `make test-mdm`,
`make test-mdm-lock` and `make test-bt-policy` run in QEMU with lab keys.

## Finish with evidence

Report the files written, the check results, what was signed or delivered to
which device, what an Admin still has to do, and what was not tested. A QEMU
result is not a board result.

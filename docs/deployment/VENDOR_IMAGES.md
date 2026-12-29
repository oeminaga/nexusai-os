# Vendor images

One file, `vendor.yaml`, describes a NexusAI OS image with your name, logo, app,
models and network settings. You can build it yourself, or send the folder to the
project and have it built from the same file: both use the same command.

Boards: Orange Pi 5B and Orange Pi 5 Plus.

## Build one

```bash
make vendor-new VENDOR=my-product                # copy of the example
make vendor-check VENDOR=my-product/vendor.yaml  # names every mistake, builds nothing
make vendor-image VENDOR=my-product/vendor.yaml  # dist/vendor/<vendor>-<board>-<version>.img
```

Needs the build tools from the Get started page, plus `pip install pyyaml pillow`.
Next to the image you get its SHA-256 and a `.json` record: the source commit, the
hash of your vendor file, the models and the apps.

## What the file can change

| Setting | Meaning |
|---|---|
| `vendor`, `version`, `board` | Short name (`a-z`, `0-9`, `-`), the version of your image, `orangepi-5b` or `orangepi-5-plus` |
| `brand.name`, `company`, `model` | Shown at boot, in the console, over SSH and in the browser |
| `brand.logo` | Square picture, 128x128 or larger; scaled to 128x128 on black |
| `apps` | A folder with one sub-folder per app, each with a `main.py` (small `.nxg` files beside it are included, and with `main` lines in its profile the other `.py` files too). An [`app.profile`](../development/app-profile.md) beside it says what happens when the app closes, crashes or hangs, and what is kept |
| `startup_app` | One of your apps, or an example app. Opens after boot; any key in the first 5 seconds cancels it |
| `startup_keep` | `true`: the startup app starts again whenever it ends, whatever its `app.profile` says |
| `models` | A list of names, or `name: path` for your own pack. Names: `chat`, `planner`, `coder`, `speech`, `olmoe-2bit`, `olmoe-3bit`, `olmoe-4bit`, `qwen3-4b` and `bitnet-2b` (both 5 Plus). `chat` is needed as soon as any other model is included |
| `network` | `address` with prefix, `gateway`, `dns`; without them the device uses DHCP. `wifi` (5 Plus only): `ssid` and `password_file` |

Every file you name must be inside the folder of `vendor.yaml`: absolute paths, `..`
and links are refused, so building from a folder someone sent you cannot copy files of
your computer into the image.

An unknown setting is refused, so a typing mistake cannot be missed.

## Develop your own app

An app is a folder with a `main.py`. Start from `apps/acme-welcome` in the example, or
from the editor's New App command, which creates `examples/nxtools/<name>/` with a brief
for a coding assistant. When it is ready, **move** that folder into your `apps` folder: a
name that also exists under `examples/nxtools` is refused.

Try it before building an image. `make run` starts the system in QEMU. Set up the SSH
connection once (`sshd start` on the device, your admin key, the device's host key), as
described in [remote-developer-tool.md](../development/remote-developer-tool.md). Then:

```bash
python3 tools/nxdev.py tool push my-app my-product/apps/my-app/ --run
```

The same command sends it to a board. Put the connection options from that guide
(`--host`, `--port`, `--identity`, `--known-hosts`) before `tool push`.
`make vendor-check` finds syntax errors, but it does not run the app. Modules, sandbox rules and
file access: [APP_DEVELOPMENT.md](../development/APP_DEVELOPMENT.md). Only Python apps are
built into a vendor image; Rust (Wasm) apps are installed on the device afterwards, see
[rust-apps.md](../development/rust-apps.md).

## Good to know

- **Keys.** Each card makes its own file-system key at first boot. The image carries none.
- **Wi-Fi password.** It is stored readable in the image. Do not publish such an image.
- **Saved state.** An app's `state disk` stays in memory until an Admin of the site allows
  storage at the device. The image cannot allow it.
- **Models.** `default` uses the pack in `.state/` (see `make help` for the download and
  pack targets). You are responsible for the licence of every model you ship.
- **The built-in help** still uses the project's names in its text.
- **Medical listeners** (FHIR, HL7, DICOM, IEEE 11073) are not part of these images.
- **Signing.** Images are unsigned unless you supply your own boot keys, see
  [FLASHING.md](FLASHING.md).
- **Licence.** NexusAI OS is GPL-2.0-only. If you pass an image or a device on, offer the
  complete matching source, your kernel changes included. The `.json` record names
  the commit to offer. This is not legal advice.
- **Responsibility.** You decide what you use NexusAI OS for, and you are responsible for the
  safety and approval of a product built on it. It is not certified as a medical device.

## What has been tested

`make test-vendor-image` boots the example in QEMU: name, app, its
`app.profile` and the startup app. The
Orange Pi 5B example image builds. No vendor image has been started on a board yet,
and an image with models has not been built through this command.

# Changelog

## 0.5.0

- New projects tell the coding agent about Bluetooth sensors and pairing, joining
  Wi-Fi, signing people in with their organisation's account (`sso`), and reading
  PDF, HTML, Word and PowerPoint files.
- **Sign Python App** names the rights `bluetooth`, `bluetooth-manage` and `wifi`.
- Two more guides open from the side bar: Bluetooth in apps and app sign-in.
- The assistant skills cover Bluetooth lines in management profiles, playbooks
  and channels in packages, the agent's document, Bluetooth and Wi-Fi tools, and
  a whole-screen live picture with detector results.
- Build tools: minimatch 11.0.31.

## 0.4.0

- **Add a Main to an App**: an app can have up to 8 mains that run side by side.
  The command adds the line to `app.profile` and creates the file. In the
  command-line tool: `add-app-main`.
- **Check App Project** checks the file of every main too, and finds a window
  loop in `main.py` that would keep the mains from starting.
- New projects tell the coding agent about several mains.
- The **New App** library list offers `pdf` and `doc` (HTML, Word, PowerPoint) when your clone
  of the repository has them.

## 0.3.0

- **Sign Python App** and **Deploy Python App**: give an app a signed manifest
  with exactly the rights you list, and push it to a device. A manifest made for
  other code is refused before the upload.
- **Add app.profile to an App**: what the device does when the app closes,
  crashes or hangs. **Check App Project** checks the file.
- Guides for medical access, `app.profile` and device management open from the
  side bar.
- New projects tell the coding agent about `app.profile` and patient data.
- The same steps in the command-line tool: `new-app-profile`, `sign-app` and
  `push-app`.

## 0.2.1

- The readme explains how to install from the Marketplace and that the extension
  needs a clone of the NexusAI OS repository.

## 0.2.0

First version prepared for the Visual Studio Marketplace.

- Build the NexusAI OS kernel, run it in QEMU, and run the host and QEMU tests.
- Create, build, sign and install EL0 and native EL1 drivers in C or Rust.
- Create MicroPython app projects for AI coding agents, then deploy and run them.
- Write, check and deploy agent workflow files and packages.
- Start, prove, build and deploy Rattle apps (experimental). The proofs cover
  the app's source, not the WebAssembly module that runs on the device.
- Show device status, list drivers and open an SSH console.

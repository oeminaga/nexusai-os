# Changelog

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

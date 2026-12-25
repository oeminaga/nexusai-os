---
name: nexusai-app
description: Create, change, check, run and deploy an app for NexusAI OS - a MicroPython app with an NXUI window made from a GUI template (examples/nxtools), or a sandboxed Rust/WebAssembly app (examples/nxapps). Use for requests such as "make an app that ...", a form, badge, counter, checklist, dashboard, camera or voice app for the device, fixing an existing app, or running one in QEMU or on a board.
---

# Apps for NexusAI OS

Work in the NexusAI OS repository root. An app is a small project that is
checked on the host and pushed to a device over SSH. No OS rebuild is needed.

## Pick the kind of app

| The request needs | Make | Follow |
| --- | --- | --- |
| A window, a form, camera, voice, the local model, files | MicroPython app (the default) | this file |
| Ordinary Rust, console input and output, computing, own files | Rust app compiled to WebAssembly | "Rust apps" below |
| Contracts with machine-checked proofs | Rattle app | `.agents/skills/nexusai-rattle/SKILL.md` |
| A list of existing device tools run in order, or a configured agent | Workflow or package | `.agents/skills/nexusai-workflow/SKILL.md` |
| Chat, document answers, speech or a model in the app | MicroPython app | this file and `.agents/skills/nexusai-ai/SKILL.md` |
| Detector boxes or masks over a picture | MicroPython app from `vision_overlay` | this file and `.agents/skills/nexusai-vision-gui/SKILL.md` |
| A new bus device or an interrupt | Driver | `.agents/skills/nexusai-driver/SKILL.md` |

A Wasm app has no window, network or model access. If the request needs one of
those, make a MicroPython app.

## 1. Create the project

Look at what exists first: `examples/nxtools/README.md` lists finished apps.
To change an existing app, skip to step 2.

```bash
node tools/vscode-nexusai/src/cli.js list-app-parts
node tools/vscode-nexusai/src/cli.js new-app --name visitor-count \
  --task "count visitors at the front desk" \
  --template counter --lib ui --skill daily-check
```

- `--name` is 1 to 24 characters from `[a-z0-9_-]`. An existing project is
  never overwritten.
- `--template` is the closest window in the list. Leave it out only when none
  fits.
- `--lib` (repeatable) is each Python module the app imports. `--skill`
  (repeatable) is an on-device agent skill for checking the device later; it
  is not part of the app.

The project is `examples/nxtools/<name>/`. Its `main.py` starts as the
template with default values and already opens a window.

## 2. Write `main.py`

Read the project's `AGENTS.md` and `APP_BRIEF.md` when they exist, then the
references for what the app uses:

- windows: `docs/gui/nxui.md` (every widget, attribute and error code);
- each module: `docs/python_api/<module>.md`.

Rules:

- Never invent a module, function, widget or attribute. If the reference does
  not have it, say so and offer what does exist.
- The device runs MicroPython, not CPython. The built-in modules (`json`,
  `math`, `re`, `random`, `collections`, `struct`, `binascii`, ...) hold less
  than in CPython: read `docs/python_api/stdlib.md` before using one.
  `datetime`, `itertools`, `functools` and `threading` are not there. For waiting work use a `timer` widget or the
  `asyncio` shim.
- Prefer one NXUI document (`import ui`, `ui.load(...)`, `app.run()`) and keep
  the template's structure unless the task needs another one.
- The app may write only under `/sandbox/<name>/`. A write elsewhere is
  refused; do not try to change the file ACL.
- Handle a missing camera, microphone, network or model with a message in the
  window. A denied kernel call often returns `-1`, `False` or `None` instead
  of raising; the module's page says which.
- Put no password, API key or real patient data in the source. Sample content
  is a placeholder and must read as one.
- Patient records in a Python app (`import records`, or raw with
  `fhir.remote_*` / `hl7.remote_patients`) and sending readings to an EHR
  (`import results`) need a signed app and an Admin's approval per server;
  follow `docs/development/app-medical-access.md`. Show `notes` and `records`
  beside the answer, never print patient data, never send again after
  `"unknown"`. Use `records-ask`; add `records-search` (raw records, a separate
  approval) or `results-unattended` only when the user asks for it.
- An app cannot give itself a permission, start the detector or enable a
  medical listener. Those are the operator's actions on the device.

## 3. Check after every edit

```bash
node tools/vscode-nexusai/src/cli.js check-app --name visitor-count
```

It finds leftover `{{slot}}` placeholders, syntax errors, NXUI errors and
imports the project does not list. To use one more documented module, add it to
`libraries` in `nexusai-app.json`. Fix every problem and run it again. It does
not run the app and cannot see a method that MicroPython lacks. An app without
`nexusai-app.json` (written by hand) cannot be checked this way: say so.

## 4. Run it

A pass in step 3 is not a run. Pushing changes a device, so confirm the target
host with the user first; an explicit request to deploy to a named device is
that confirmation. Global options come before the subcommand:

```bash
python3 tools/nxdev.py --host 127.0.0.1 --port 2222 --user admin \
  --identity /path/to/admin_key --known-hosts /path/to/known_hosts \
  tool push visitor-count examples/nxtools/visitor-count/ --run
```

ESC closes the window. Later, `app run visitor-count` on the device console or
`nxdev ... tool run visitor-count` starts it again. Fetch a file it wrote with
`nxdev ... pull /sandbox/visitor-count/<file> <file>`. SSH key setup is in
`docs/development/remote-developer-tool.md`.

Never add `--insecure` except for an explicit isolated-lab request, and never
read or print private-key contents. If the device refuses, report the refusal;
do not work around it.

With no device available, `make test-app-new` boots QEMU, pushes the sample
apps and runs them. It proves the path works, not that a new app does.

Starting an app at every boot is the operator's choice: `startup set <name>`
on the device console with an Admin sign-in, or `make flash STARTUP_APP=<name>`.

## Rust apps

Read `docs/development/rust-apps.md` first: it has the limits, the supported
WASI calls and what `app run` prints. Write the crate in
`examples/nxapps/<name>/` with the crate name equal to the directory name.
Copy the release profile and the empty `[workspace]` table from
`examples/nxapps/hello/Cargo.toml`: the table keeps the app out of the kernel
workspace.

```bash
make app-build APP=examples/nxapps/my-app
python3 tools/nxdev.py --host 127.0.0.1 --port 2222 --user admin \
  --identity /path/to/admin_key --known-hosts /path/to/known_hosts \
  app push my-app target/nxapps/my-app.wasm --run
```

- The kernel image needs the `wasm-apps` feature.
- Without a signed manifest the app has no file access. Signing
  (`make app-sign`) is the user's act: run it only on request, pass keys by
  path, and sign again after every rebuild with a higher `VERSION`.
- Ask for the fewest capabilities that do the task.

## Finish with evidence

Report the files written, the last check result, whether the app was run, and
where (QEMU or which board). State what was not tested. Never claim production
readiness, certification or physical-board verification from a host or QEMU
result.

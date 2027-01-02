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
| Detector boxes or masks over a picture, or a whole-screen live picture | MicroPython app from `vision_overlay` or `examples/nxtools/hdmi-detect-gui` | this file and `.agents/skills/nexusai-vision-gui/SKILL.md` |
| Patient records, an EHR, FHIR, HL7, DICOM or 11073 data | MicroPython app, usually signed | this file and `.agents/skills/nexusai-medical/SKILL.md` |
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
- Text, tables and pictures of an HTML, Word (`.docx`) or PowerPoint (`.pptx`)
  file: `import doc`, see `docs/python_api/doc.md`. Old `.doc` / `.ppt` files are
  refused.
- Text, tables and figures of a PDF file, from a path or an `https://` address:
  `import pdf`, see `docs/python_api/pdf.md`. It has no OCR; tell the user when a
  page is a scan. A table with `ruled` False has guessed columns: say so.
- Show HTML pages (help, an intranet): `gui.Browser`, see "Browser" in
  `docs/python_api/gui.md`. Simple CSS only, no JavaScript and no forms: tell the
  user when their page needs these. Use `on_navigate` to keep people on the pages
  they may see. A server must first be set up on the device; files need nothing.
- Read a Bluetooth sensor: `import bluetooth`, see `docs/python_api/bluetooth.md`;
  copy the pattern of `examples/nxtools/heart-rate` (steps: `docs/development/bluetooth-python.md`).
  The app may switch the radio on (`bluetooth.on()`) and pair (`dev.pair()`,
  then show the six digits to a person before `dev.confirm(True)`); a signed app
  needs `bluetooth` in `--caps`, and `bluetooth-manage` for the switch and pairing.
  Under a site's signed profile the app cannot switch and pairs only listed sensors.
  Join Wi-Fi with `wlan.WLAN().connect(ssid, password, save=True)` (right `wifi`).
  Pairing is not tested with a real radio. A script the agent writes may scan,
  connect, read, write and pair on its own connections, and join Wi-Fi, but not switch the radio.
- Never put a Wi-Fi password in the source, a log or a prompt for a model; ask
  for it in the window. A refusal by a site's policy is final: show it.
- A second monitor (Orange Pi 5 Plus): `display.second()` or
  `gui.App(display=1)`, see `docs/python_api/display.md`. Not run on a board.
- People sign in to the app with their organisation's account (SSO): `import sso`,
  see `docs/python_api/sso.md`. Never build a password field for such an account.
  SAML works only through a server such as Keycloak. It gives no rights on the
  device; tell the user what the page says to set up on the server and the device.
- Patient records (`records`, `fhir.remote_*`, `hl7.remote_patients`) and
  sending readings to an EHR (`results`) need a signed app and an Admin's
  approval per server. Follow `.agents/skills/nexusai-medical/SKILL.md`.
- An app cannot give itself a permission, start the detector or enable a
  medical listener. Those are the operator's actions on the device.

## 3. Check after every edit

```bash
node tools/vscode-nexusai/src/cli.js check-app --name visitor-count
```

It finds leftover `{{slot}}` placeholders, syntax errors, NXUI errors, mistakes
in `app.profile` and imports the project does not list. To use one more documented module, add it to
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
What the device does when that app closes, crashes or hangs, and the state it
keeps, goes into `app.profile`: `new-app-profile --name <name>` writes a first
one, and `add-app-main --name <name> --module <module>` adds a main that runs beside
the others. See `.agents/skills/nexusai-fleet/SKILL.md`.

## Signed Python apps

An unsigned app runs with the rights every script has. A signed one runs in a
fresh interpreter with exactly the rights in its manifest. Sign when the app
needs patient records or EHR access, or when the user asks for it:

```bash
node tools/vscode-nexusai/src/cli.js sign-app --name my-app \
  --key /path/to/ed.pem --mldsa-key /path/to/pq.pem \
  --script-id 40 --version 1 --caps fs-read,audit-write
node tools/vscode-nexusai/src/cli.js push-app --name my-app --host <address>
```

Rights an app may ask for (`python3 tools/py_app.py sign -h` prints the list):
`fs-read`, `fs-write`, `audit-write`, `network-out`, `network-in`, `hw-bus`,
`microphone`, `ambient-listen`, `med-stream`, `bluetooth`, `bluetooth-manage`,
`wifi`, `detect` (start the real-time detector with the app's own models,
`cv2.detect_on`), and the medical ones (`records-ask`, `results-send`,
`results-unattended`, `records-search`) that also need an Admin's approval.
Ask for the fewest that do the task and tell the user what each one allows.

- Signing is the user's act: run it only on request and pass keys by path.
- Without `audit-write` the app prints nothing, not even an error; without
  `fs-read` it cannot import its own files.
- Every change of a `.py` file or `app.profile` needs a new signature with a
  higher version. `push-app` refuses a manifest made for other code.
- Push a signed app with `push-app`, not `tool push`, and start it on the device
  with `app run <name>`.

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

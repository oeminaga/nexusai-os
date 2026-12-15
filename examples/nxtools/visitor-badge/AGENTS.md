# visitor-badge: NexusAI OS app project

This directory holds one MicroPython app for NexusAI OS. It was assembled
in the editor from a GUI template, libraries and agent skills; the
assembly is in `APP_BRIEF.md`.

Instructions for an AI coding assistant working here:

- Read `APP_BRIEF.md` first. Write the app in `main.py` and nowhere else
  unless the developer asks.
- The device runs MicroPython, not CPython. Use only the modules listed in
  the brief and read their reference page under `docs/python_api/` before
  calling them. Never invent a function or a widget.
- Built-in types are smaller too: `str.partition` and the `math` module
  are not there. The host check cannot see a missing method; only a run
  on the device can, so run the app before you call it done.
- A window is an NXUI document; the reference is `docs/gui/nxui.md`. Keep
  the structure of the template unless the task needs something else.
- `main.py` must not contain a `{{slot}}` placeholder when you are done.
- The app runs as a sandboxed tool. Files it writes go under
  `/sandbox/visitor-badge/`, where the starting `main.py` already points.
  The sandbox rules are in
  `docs/development/APP_DEVELOPMENT.md`.
- Check the app on this machine after every edit:

  ```bash
  node tools/vscode-nexusai/src/cli.js check-app --name visitor-badge
  ```

  It finds leftover placeholders, syntax errors and imports the brief does
  not list. It does not prove the app runs on the device. To use another
  documented module, add it to `libraries` in `nexusai-app.json` first.
- Deploy with the command in the brief only after the developer confirmed
  the target host. Never use `--insecure` unless the developer asks for it
  on an isolated lab device, and never read or print private-key contents.
- Report what was checked and what was deployed. A host or QEMU result is
  not a physical-board result.

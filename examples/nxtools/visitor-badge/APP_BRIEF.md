# visitor-badge

## Task

register a visitor with full name and company, show a QR code of the entry and keep every entry in a file

## Starting point

`main.py` starts as the builtin GUI template `badge` (`assets/gui_templates/badge.py`) with every value at its default, so it already opens a window. Change the values and the code to do the task.

Values the template was filled with:

- `field1` = `First name`
- `field2` = `Last name`
- `field3` = ``
- `symbology` = `qr`
- `save_path` = ``
- `title` = `Badge`

## Libraries

Device Python is MicroPython with the NexusAI shims. Import only these, plus what the template already imports; read the reference page before using a module.

- `ui`: `docs/python_api/ui.md`
- `barcode`: `docs/python_api/barcode.md`

## Agent skills

Skills run on the device through the agent, not from `main.py`. Use them to check the device after a deploy:

- `agent skill run display-check`: Display check: video output mode and input devices

## Check

Run this after every edit and before a deploy. It refuses a leftover placeholder, a syntax error and an import the brief does not list:

```bash
node tools/vscode-nexusai/src/cli.js check-app --name visitor-badge
```

## Deploy

After the developer has reviewed `main.py` and confirmed the target:

```bash
python3 tools/nxdev.py tool push visitor-badge examples/nxtools/visitor-badge/ --run
```

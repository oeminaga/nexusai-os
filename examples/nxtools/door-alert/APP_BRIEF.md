# door-alert

## Task

warn the operator that the door is open; the warning closes by itself after 3 seconds

## Starting point

`main.py` starts as the builtin GUI template `alert_box` (`assets/gui_templates/alert_box.py`) with every value at its default, so it already opens a window. Change the values and the code to do the task.

Values the template was filled with:

- `title` = `Alert`
- `message` = `Something happened.`
- `interval` = `5`

## Libraries

Device Python is MicroPython with the NexusAI shims. Import only these, plus what the template already imports; read the reference page before using a module.

- `ui`: `docs/python_api/ui.md`

## Agent skills

Skills run on the device through the agent, not from `main.py`. Use them to check the device after a deploy:

- `agent skill run display-check`: Display check: video output mode and input devices

## Check

Run this after every edit and before a deploy. It refuses a leftover placeholder, a syntax error and an import the brief does not list:

```bash
node tools/vscode-nexusai/src/cli.js check-app --name door-alert
```

## Deploy

After the developer has reviewed `main.py` and confirmed the target:

```bash
python3 tools/nxdev.py tool push door-alert examples/nxtools/door-alert/ --run
```

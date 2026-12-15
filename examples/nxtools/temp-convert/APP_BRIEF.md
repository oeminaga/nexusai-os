# temp-convert

## Task

type a temperature in Celsius and show it in Fahrenheit, keeping the last conversions on screen; nothing is saved

## Starting point

`main.py` starts as the builtin GUI template `echo_panel` (`assets/gui_templates/echo_panel.py`) with every value at its default, so it already opens a window. Change the values and the code to do the task.

Values the template was filled with:

- `title` = `Echo`
- `hint` = `Type text. ENTER shows it, ESC quits.`
- `label` = `Text`

## Libraries

Device Python is MicroPython with the NexusAI shims. Import only these, plus what the template already imports; read the reference page before using a module.

- `ui`: `docs/python_api/ui.md`

## Agent skills

Skills run on the device through the agent, not from `main.py`. Use them to check the device after a deploy:

- `agent skill run display-check`: Display check: video output mode and input devices

## Check

Run this after every edit and before a deploy. It refuses a leftover placeholder, a syntax error and an import the brief does not list:

```bash
node tools/vscode-nexusai/src/cli.js check-app --name temp-convert
```

## Deploy

After the developer has reviewed `main.py` and confirmed the target:

```bash
python3 tools/nxdev.py tool push temp-convert examples/nxtools/temp-convert/ --run
```

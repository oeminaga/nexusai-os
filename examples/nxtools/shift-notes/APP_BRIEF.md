# shift-notes

## Task

handover notes for a shift: each line typed is appended to a file, and the window shows how many notes were saved in this session

## Starting point

`main.py` starts as the builtin GUI template `text_logger` (`assets/gui_templates/text_logger.py`) with every value at its default, so it already opens a window. Change the values and the code to do the task.

Values the template was filled with:

- `save_path` = `/sandbox/shift-notes/text_log.txt`
- `title` = `Text Log`
- `hint` = `Type text. ENTER saves, ESC quits.`

## Libraries

Device Python is MicroPython with the NexusAI shims. Import only these, plus what the template already imports; read the reference page before using a module.

- `ui`: `docs/python_api/ui.md`

## Agent skills

Skills run on the device through the agent, not from `main.py`. Use them to check the device after a deploy:

- `agent skill run recordings-check`: Recordings inventory with volume usage and free space

## Check

Run this after every edit and before a deploy. It refuses a leftover placeholder, a syntax error and an import the brief does not list:

```bash
node tools/vscode-nexusai/src/cli.js check-app --name shift-notes
```

## Deploy

After the developer has reviewed `main.py` and confirmed the target:

```bash
python3 tools/nxdev.py tool push shift-notes examples/nxtools/shift-notes/ --run
```

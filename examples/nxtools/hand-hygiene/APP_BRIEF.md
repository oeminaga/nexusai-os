# hand-hygiene

## Task

checklist of the four hand hygiene steps before patient contact, with a done count, kept in a file

## Starting point

`main.py` starts as the builtin GUI template `checklist` (`assets/gui_templates/checklist.py`) with every value at its default, so it already opens a window. Change the values and the code to do the task.

Values the template was filled with:

- `save_path` = `/sandbox/hand-hygiene/checklist.txt`
- `labels` = `['First', 'Second', 'Third']`
- `title` = `Checklist`

## Libraries

Device Python is MicroPython with the NexusAI shims. Import only these, plus what the template already imports; read the reference page before using a module.

- `ui`: `docs/python_api/ui.md`

## Agent skills

Skills run on the device through the agent, not from `main.py`. Use them to check the device after a deploy:

- `agent skill run fs-acl-audit`: Filesystem access audit: ACL table, volume and sandbox state

## Check

Run this after every edit and before a deploy. It refuses a leftover placeholder, a syntax error and an import the brief does not list:

```bash
node tools/vscode-nexusai/src/cli.js check-app --name hand-hygiene
```

## Deploy

After the developer has reviewed `main.py` and confirmed the target:

```bash
python3 tools/nxdev.py tool push hand-hygiene examples/nxtools/hand-hygiene/ --run
```

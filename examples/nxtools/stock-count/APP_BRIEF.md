# stock-count

## Task

count stock of four supply items: choose the item, count with plus and minus, save all four counts to a file

## Starting point

`main.py` starts as the builtin GUI template `counter` (`assets/gui_templates/counter.py`) with every value at its default, so it already opens a window. Change the values and the code to do the task.

Values the template was filled with:

- `save_path` = `/sandbox/stock-count/counter.txt`
- `start` = `1`
- `title` = `Counter`
- `label` = `Count`

## Libraries

Device Python is MicroPython with the NexusAI shims. Import only these, plus what the template already imports; read the reference page before using a module.

- `ui`: `docs/python_api/ui.md`

## Agent skills

Skills run on the device through the agent, not from `main.py`. Use them to check the device after a deploy:

- `agent skill run capacity-plan`: Capacity forecast: volume usage, heaps and recordings

## Check

Run this after every edit and before a deploy. It refuses a leftover placeholder, a syntax error and an import the brief does not list:

```bash
node tools/vscode-nexusai/src/cli.js check-app --name stock-count
```

## Deploy

After the developer has reviewed `main.py` and confirmed the target:

```bash
python3 tools/nxdev.py tool push stock-count examples/nxtools/stock-count/ --run
```

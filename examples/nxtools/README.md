# Sample apps

Six small apps made with the editor's **New App** command
(`tools/vscode-nexusai`). Each directory is a project exactly as the command
writes it - `APP_BRIEF.md` (the task and the parts), `AGENTS.md` /
`CLAUDE.md` (rules for a coding agent), `nexusai-app.json` - with `main.py`
finished from the brief. Read one next to its brief to see how much of an
app is the template and how much was written.

| App | Starts from | What it does | File it writes |
| --- | --- | --- | --- |
| `door-alert` | template `alert_box` | Shows a door warning for 3 seconds | none |
| `visitor-badge` | template `badge` | Name and company become a QR badge; each visitor is appended | `visitors.txt` |
| `hand-hygiene` | template `checklist` | Four steps to tick; the state is saved at every tick | `hygiene.txt` |
| `shift-notes` | template `text_logger` | Appends one line per note and counts them | `notes.txt` |
| `stock-count` | no template | Pick an item, count it with + and -, save all counts | `stock.txt` |
| `temp-convert` | no template | Celsius to Fahrenheit in whole tenths, integers only | none |

Files are written under `/sandbox/<app>/`: an app runs as a sandboxed tool
and a write anywhere else is refused.

These are examples of the app model. The wording, steps and item lists in
them are placeholders, not clinical content.

## Check one on this machine

```bash
node tools/vscode-nexusai/src/cli.js check-app --name stock-count
```

This checks placeholders, Python syntax, the NXUI documents and the imports.
It does not run the app, and it cannot see a method the device's MicroPython
lacks (`temp-convert` first used `str.partition`, passed this check and
failed on the device).

## Run one on a device

```bash
python3 tools/nxdev.py --host <address> tool push stock-count examples/nxtools/stock-count --run
```

The Orange Pi 5B LLM images (`make flash`) carry these six apps since
2026-12-12: there, `app run stock-count` starts one without a push
(`make test-example-apps`, QEMU; board-untested).

Close the window with ESC. Fetch what it wrote:

```bash
python3 tools/nxdev.py --host <address> pull /sandbox/stock-count/stock.txt stock.txt
```

## What is tested

`make test-app-new` boots the OS in QEMU, pushes every app here, types into
the five that take input through the emulated keyboard and compares the
files they wrote. None of them has been run on a board.

## Start your own

In the editor: **NexusAI: New App**. From a terminal:

```bash
node tools/vscode-nexusai/src/cli.js list-app-parts
node tools/vscode-nexusai/src/cli.js new-app --name my-app --task "what it should do" --template checklist
```

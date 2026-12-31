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
| `hdmi-overlay` | no template, written by hand (no brief files) | Shows the HDMI input live over the whole screen (`camera src=live full=on`) and draws a grid, a moving box and a status line over it with `app.overlay`; ESC closes | none |
| `hdmi-overlay-gui` | no template, written by hand (no brief files) | The same picture and drawing with the `gui` toolkit: a `gui.LiveView` over the whole screen, `view.overlay` from a timer; ESC closes | none |
| `hdmi-detect-gui` | no template, written by hand (no brief files) | The live picture over the whole screen with the results of the background detector and segmenter drawn over it (boxes, coarse mask cells, a status strip). Reads only; the operator starts detection first (`camera hdmi`, then `detect on ... source=view run=core`, see the top of its `main.py`). The two models beside it have RANDOM weights: a pipeline rehearsal, never a finding | none |
| `help-browser` | no template, written by hand (no brief files) | Shows the HTML pages in its `help/` folder with `gui.Browser` and lets nobody leave that folder. Images that embed the examples carry only `main.py`; it then shows how to add the pages ([Browser](../../docs/python_api/gui.md)) | none |
| `bt-scan` | no template, written by hand (no brief files) | Lists the Bluetooth sensors nearby, the strongest first. Needs Bluetooth switched on ([guide](../../docs/development/bluetooth-python.md)) | none |
| `heart-rate` | no template, written by hand (no brief files) | Type the name of a Bluetooth heart rate sensor and see its live value. A display example without alarms; it saves nothing | none |
| `staff-sign-in` | no template, written by hand (no brief files) | People sign in with their organisation's account (`sso`) before the window opens. Set the address of your sign-in server first; until then the window says why nobody can sign in ([what to set up](../../docs/python_api/sso.md)) | none |
| `ward-round` | no template, written by hand (no brief files) | Id, family name and birth date, then **Last potassium** (`records.ask`) or **Send readings** (`results.send`, a clinician confirms on the device's own panel). Unsigned here, so each button shows what is still missing; the steps are in [the guide](../../docs/development/app-medical-access.md). Images with `example-apps` carry it; without `medical-remote` / `medical-send` its buttons say "not in this image" | none |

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

`make test-app-new` boots the OS in QEMU, pushes every app of the table
up to `temp-convert`, types into
the five that take input through the emulated keyboard and compares the
files they wrote. None of them has been run on a board. `bt-scan` and
`heart-rate` run in `make test-bt` against a simulated sensor. `ward-round` is only
checked on the computer (`check-app`): it needs a hospital's server.

## Start your own

In the editor: **NexusAI: New App**. From a terminal:

```bash
node tools/vscode-nexusai/src/cli.js list-app-parts
node tools/vscode-nexusai/src/cli.js new-app --name my-app --task "what it should do" --template checklist
```

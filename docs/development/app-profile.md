# app.profile: how the device treats your app

A text file beside your app's `main.py`. It says what the device does when the app
is closed, crashes or stops responding, and how much of its state is kept.

Python apps only. Tested in QEMU (`make test-app-profile`), not yet on a board.

## The file

```
nxapp 1
name ward-monitor        # the folder's name
version 1.4.0
on-exit restart          # restart | stop: a person closed it, or it finished
on-crash restart         # restart | stop: it ended with an error
on-hang 30               # 5-3600 s without a sign of life: stop it, start it again
state disk 64            # none | memory <KiB> | disk <KiB>, up to 256 KiB
screensaver off          # off: no screensaver while this app runs
main monitor             # optional, see "Several mains"
main logger restart
end
```

`on-hang`, `state`, `screensaver` and `main` may be left out. An unknown line is refused, so a
typing mistake is not missed. Check it on your computer:

```bash
python3 tools/app_profile.py check my-product/apps/ward-monitor
```

On the device, `app profile ward-monitor` shows what is in force. If the file has a
mistake, the app runs without it and the console says why; an image with such an app is
not built.

The file gives an app no rights and cannot make it the startup app. In a signed app the
signature covers it.

## Several mains

An app can have up to 8 mains that run side by side. Each is a file in the app's folder
with an `async def main()`, and has a line in the profile:

```
main monitor             # monitor.py; when it ends, the app ends
main logger restart      # logger.py; starts again by itself
main greeting stop       # greeting.py; may end, the others go on
```

```python
# logger.py
import asyncio

async def main():
    while True:
        write_line()
        await asyncio.sleep(1)
```

The VS Code command **Add a Main to an App**, or `add-app-main` of its command-line tool,
writes the line and the file.

The app still needs a `main.py`. It runs first, for setup, and may be empty. The mains start
when its last line is reached, so it must not run a loop of its own.

| Line | The main ends or fails |
|---|---|
| `main monitor` | The app ends the same way; `on-exit` or `on-crash` decides |
| `main logger restart` | Only this one starts again, after 5 seconds. If it keeps ending, the wait doubles up to 60 seconds |
| `main greeting stop` | It stays ended. When no main is left, the app ends, with an error if one of them failed |

- **They take turns on one thread.** A main that computes for long without `await` holds up
  all others. For a window, use `await app.run_async()`.
- **No core can be chosen.** Python on this device is one interpreter on one core; a line with
  `core` is refused. Work the OS spreads over the cores by itself, such as `cv2` operations
  and the models, does so for every main.
- **`alive()`** counts when every running main has called it, so a stuck main is noticed.
- **A main that starts again** gets new tasks; the ones it had started are cancelled first. Its
  module is not loaded again: variables outside `main()` keep their values.
- **`save()`** keeps one state for the whole app. Let one main save it.
- **`sys.exit()`** in any main ends the app.
- Such an app runs in a fresh interpreter and imports only OS modules and files from its own
  folder. A file with the name of an OS module, such as `audio.py`, is not found.
- The mains start with `app run <name>` and in the startup app, not with
  `python run /sandbox/<name>/main.py` and not for the agent.

An image takes all `.py` files of the folder along when the profile has a `main` line, but not
those in sub-folders.

## When the device starts the app again

The restart rules apply to the **startup app**, the one the device opens by itself.

| How it ended | Rule |
|---|---|
| Closed by a person, Ctrl-C, or the last line reached | `on-exit` |
| An error nobody caught | `on-crash` |
| No `alive()` for the set time | always started again |

The first restart comes after 5 seconds. If the app keeps failing, the wait grows to
60 seconds and stays there; the device never gives up. Ctrl-C at the prompt holds the
restart for 2 minutes after the last key.

A choice of the hospital comes first: with `startup keep`, in its management profile or
set by an Admin, the app always starts again. If its management profile names the SHA-256
of the app and other code is on the device, the app is not started. After an update,
the hospital therefore needs to deliver a profile with the new SHA-256.

A fault that takes the whole device down restarts the device, and the startup app with
it. The device does not count such restarts.

## Keep the state

The device cannot save the memory of a crashed app: that memory may be what made it
crash. Your app says what matters, with the module [`app`](../python_api/app.md):

```python
from app import restore, save, alive

old = restore()                          # None at the first start
state = old.state if old else {"bed": 2}
if old:
    status.text = "Values from " + old.when   # "2026-12-25 14:03:00 UTC, 5 min ago"

save(state)                              # whole or not at all
alive()                                  # where the real work is done
```

**A restored value is an old value.** Never show it as a live measurement. Show
`old.when` with it until a new one has arrived.

| `state` | Survives |
|---|---|
| `memory` | The app's end, not a restart of the device |
| `disk` | Also a restart and a power cut, once an Admin of the site allowed it and if the image keeps its storage key |

Vendor images made with `make vendor-image` keep their storage key. Other board images
do not by default: `restore()` then finds nothing after a restart.

With `state disk`, `save` puts the state in memory at once and on storage at most every
5 seconds and when the app ends. A power cut can cost the last 5 seconds.

An app with `state` imports only the modules of the OS and the files in its own folder, signed
or not: nothing from `/packages` or `/lib`. Copy a library it needs into the folder.

The state belongs to exactly this code. After any change of the app it starts empty, and
an Admin has to allow storage again. If the app fails three times in a row within a minute
of getting its state back, the state is set aside and the app starts empty. The first state set
aside is kept; if the empty app fails the same way, its newer state is deleted.

### What an Admin does

```
app state                                             # list: names and sizes, no contents
app state allow ward-monitor --by <admin> <password> <code>   # state disk may go to storage
app state deny  ward-monitor --by ...
app state back  ward-monitor --by ...                 # use the state that was set aside, not the newer one
app state clear ward-monitor --by ...                 # delete it
```

Only at the device's own console, never by the agent. A state may hold patient data: no
command shows it, and no other app, script or agent can read it. For this, an app with
`state` runs in a fresh Python interpreter whose memory is overwritten at the end: variables
of the Python prompt are lost, and the app cannot stay open in the background. Your own
`print` and log lines are not covered: never print the state.

## Build it into an image

In a [vendor image](../deployment/VENDOR_IMAGES.md), put `app.profile` into the app's
folder and name the app as `startup_app`. `startup_keep: true` starts it again whatever
its profile says.

Without `vendor.yaml`:

```bash
make flash VENDOR_APPS=my-product/apps STARTUP_APP=ward-monitor
make flash VENDOR_APPS=my-product/apps STARTUP_APP=ward-monitor STARTUP_KEEP=1
```

A choice saved on the device or delivered in a management profile replaces the image's.
Neither the image nor the vendor can allow `state disk`: the site's Admin does.

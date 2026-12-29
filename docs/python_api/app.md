# `app` — keep an app's state and show that it is alive

- **Source:** `micropython_port/app.py`
- **Import:** `from app import restore, save, alive, forget, NotKept`
- **Native FFI:** `_app`
- **Category:** Apps
- **Needs:** an [`app.profile`](../development/app-profile.md) beside `main.py`

Works in `app run <name>` and in the startup app, not at the Python prompt. If a file
`app.py` lies in your app's folder, that file is imported instead.

Tested in QEMU, not yet on a board.

## Example

```python
from app import restore, save, alive

old = restore()
state = old.state if old else {"count": 0}
if old:
    print("from before the restart:", old.when)

while True:
    state["count"] += 1
    save(state)
    alive()
```

## Functions

### `save(state)`

Keeps `state`, anything `json.dumps` takes, in place of the last one: whole or not at all.
With `state disk` it also goes to storage, at most every 5 seconds and when the app ends.

- **Raises:** `NotKept` with the reason: no `state` in `app.profile`, larger than it
  allows, 16 apps have a state already, or a script of the agent. The state saved before
  is still there.

### `restore()`

- **Returns:** `Restored`, or `None` when nothing is kept, the app's code changed or the
  state was set aside.

### `alive()`

The sign of life for `on-hang <seconds>`. The time runs only when the device started the
app itself. Call it where the real work is done, not in a timer of its own. With
[`main` lines](../development/app-profile.md#several-mains) it counts when every running main
has called it.

### `forget()`

Deletes the saved state and one that was set aside, for example when a patient is discharged.

## `Restored`

| Attribute | Meaning |
|---|---|
| `state` | What `save` got |
| `when` | Time and age as text; always show it with the values |
| `saved_at` | Unix seconds, `None` when the clock was not set |
| `age` | Seconds since then, `None` when unknown |

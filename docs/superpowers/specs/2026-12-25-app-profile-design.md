# App profile: how the OS treats a vendor's app

Status: approved by the owner, 2026-12-25, with the recommendations below.

## Why

A vendor knows how an app must behave when something goes wrong; the OS does
not. Today the vendor can only choose the startup app (`vendor.yaml`), and the
hospital or an Admin can say `startup keep`. The app cannot say "restart me, and
give me back what I knew".

## What exists and is reused

| Piece | Today |
| --- | --- |
| Restart after the end | `startup keep`, 5 to 60 s, never given up |
| Rights of an app | signed manifest (NSMF), a fixed binary format without room for settings |
| Signature over the code | covers `.py` and `.mpy` files, not data files |
| Files of an app | its own folder `/sandbox/<name>/` |
| A stuck kernel | watchdog resets the device. A stuck app is not noticed |

## Approaches

1. **A text file in the app's folder, covered by the app's signature**
   (recommended). The vendor ships and signs one folder; no second format of
   rights.
2. Fields in `vendor.yaml`. Works only for apps built into an image, not for one
   delivered later.
3. A section of the package format (`nxpackage/1`). That format is for agents,
   tools and policies and would have to learn about apps first.

## The file

`/sandbox/<name>/app.profile`:

```
nxapp 1
name ward-monitor
version 1.4.0
on-exit restart          # restart | stop: somebody closed it
on-crash restart         # restart | stop: it ended with an error
on-hang 30               # seconds without a sign of life, then restart
state disk 64            # none | memory | disk, and at most this many KiB
screensaver off
end
```

Unknown lines are refused, as in `nxmdm`. It gives an app no rights: those stay
in the signed manifest. For a signed app the signature covers this file too; the
digest of an app without the file does not change.

## Preserving information

The OS cannot save the memory of a crashed app and give it back: that memory may
be what made it crash. The app says what matters:

```python
from app import restore, save, alive
old = restore()                    # .state, .when, .saved_at, .age
state = old.state if old else {"bed": 2, "since": None}
save(state)          # whole or not at all; the previous one stays until then
alive()              # sign of life for on-hang
```

| `state` | Survives |
| --- | --- |
| `memory` | A crash or close of the app |
| `disk` | Also a restart and a power cut, **if the image keeps its storage key**. Board images by default do not, and `app.restore()` then finds nothing |

If the app ends within a minute three times in a row right after a restore, the
saved state is set aside (not deleted) and the app starts empty, so that a bad
state cannot keep it down.

A saved state may hold patient data. It goes into no log and no report, no other
app or agent can read it, and `disk` needs a decision by the hospital (below).

## Who decides

The hospital's management profile comes first, then the Admin's choice at the
device, then the app's profile. The app's profile applies to whichever app the
device starts; it cannot make itself the startup app.

The vendor sets the startup app, `startup_keep` and the app's profile when the image
is built or flashed (owner, 2026-12-25): `vendor.yaml`, or `make flash
VENDOR_APPS=<folder> STARTUP_APP=<name> [STARTUP_KEEP=1]`.

## Not included

Restarting the whole device because an app fails: other things on it may be in
use. Resource limits and installing apps.

## Decided (owner, 2026-12-25)

1. An Admin of the hospital allows `state disk` per app; the vendor's word alone
   is not enough. Until then the state is kept in memory only.
2. Python apps first (restart, state, hang), then Wasm apps.
3. Restored measurements never look like live ones: `app.restore()` always gives
   the time of saving with the data, and the guide and examples show it.

# Use Bluetooth from Python

Your app can find Bluetooth sensors, read their values, receive live values and
write to them. This guide goes from the first scan to a finished window. All
functions are listed in [the module reference](../python_api/bluetooth.md).

## What it can talk to

The device looks for **sensors** (Bluetooth Low Energy) and connects to them.

| Other side | Works? |
| --- | --- |
| Heart rate strap, thermometer, scale, other LE sensors | Yes, if the sensor uses standard or documented values. A sensor that insists on old-style pairing is refused |
| iPhone or Android phone | Yes, with an app that acts as a sensor, for example LightBlue or nRF Connect. The phone's own Bluetooth settings page is not enough, and the device does not appear there |
| Sports watch | Yes, if it can broadcast its heart rate as a standard sensor |
| Apple Watch | Not directly. An iPhone app that passes the watch's heart rate on as a sensor may work |
| Headphones, speakers, keyboards, file transfer | No |

## Before you start

1. **An image with Bluetooth.** The Orange Pi 5 Plus card images have it. Type
   `bt status`: it says whether the radio is on.
2. **Switch the radio on.** On devices in use, the site's signed management
   profile does it ([how](mdm.md#bluetooth)). On a development board an Admin types
   `bt on --by <admin> <password> <code>` once at the device.
3. **A sensor that is sending.** No sensor at hand? Create a virtual "Heart
   Rate" device in LightBlue on a phone, switch it on, and keep the app open.

## Try the example apps

Images with the example apps have both of these ready. On other images, push them
first: `python3 tools/nxdev.py --host <address> tool push heart-rate
examples/nxtools/heart-rate --run`.

| Type | What it does |
| --- | --- |
| `app run bt-scan` | Lists the sensors nearby that send a name, the strongest first |
| `app run heart-rate` | Opens a window: type the sensor's name, press ENTER, see the live value |

Their source: [bt-scan](../../examples/nxtools/bt-scan/main.py),
[heart-rate](../../examples/nxtools/heart-rate/main.py).

## Step by step

Save each step as `main.py` in a folder and start it with
`python3 tools/nxdev.py --host <address> tool push my-sensor my-sensor/ --run`.

### 1. Find the sensor

```python
import bluetooth

for d in bluetooth.scan(5):              # listen for 5 seconds
    if d["name"]:
        print(d["addr"], d["rssi"], d["name"])
```

A value closer to 0 means a stronger signal. Many devices send no name, and
phones change their address every few minutes, so look a phone up by name each time.

### 2. See what it offers

```python
import bluetooth

NAME = "NX-HRM"                          # the name step 1 printed

sensor = [d for d in bluetooth.scan(5) if d["name"] == NAME][0]
with bluetooth.connect(sensor["addr"]) as dev:
    for c in dev.characteristics():
        can = []
        if c["props"] & bluetooth.PROP_READ:
            can.append("read")
        if c["props"] & bluetooth.PROP_WRITE:
            can.append("write")
        if c["props"] & bluetooth.PROP_NOTIFY:
            can.append("live")
        print(c["handle"], c["uuid"], ", ".join(can))
```

`uuid` says what a value is, `handle` where it is. Look values up by `uuid`, because
handles differ between products. `with` closes the connection at the end.

| `uuid` | Value |
| --- | --- |
| `2a37` | heart rate (live) |
| `2a38` | where the sensor is worn |
| `2a19` | battery in percent |
| `2a1c` | temperature (sent as an indication) |
| `2a29` | manufacturer |

### 3. Read a value once

```python
import bluetooth

NAME = "NX-HRM"
PLACES = ("other", "chest", "wrist", "finger", "hand", "ear", "foot")

sensor = [d for d in bluetooth.scan(5) if d["name"] == NAME][0]
with bluetooth.connect(sensor["addr"]) as dev:
    place = [c for c in dev.characteristics() if c["uuid"] == "2a38"][0]
    print("worn on:", PLACES[dev.read(place["handle"])[0]])
```

### 4. Receive live values

```python
import bluetooth

NAME = "NX-HRM"

sensor = [d for d in bluetooth.scan(5) if d["name"] == NAME][0]
with bluetooth.connect(sensor["addr"]) as dev:
    rate = [c for c in dev.characteristics() if c["uuid"] == "2a37"][0]
    # The switch for live values (2902) comes right after the value.
    dev.subscribe(rate["handle"] + 1)
    for _ in range(5):
        note = dev.wait_notification(5)  # None after 5 seconds without one
        if note and note[0] == rate["handle"]:
            data = note[1]
            two_bytes = data[0] & 1
            print("bpm", data[1] | data[2] << 8 if two_bytes else data[1])
```

If the switch is somewhere else, find it with `dev.descriptors(start, end)`. For an
indication, such as a thermometer, use `dev.subscribe(handle, notify=False,
indicate=True)`.

### 5. Write a value

This sends a line to one value, for example one you added to the virtual device
on your phone. Put in the `uuid` that step 2 printed with `write`.

```python
import bluetooth

NAME = "NX-HRM"
WRITE_TO = "00004e5a-0000-8000-1000-6e7862740002"

sensor = [d for d in bluetooth.scan(5) if d["name"] == NAME][0]
with bluetooth.connect(sensor["addr"]) as dev:
    target = [c for c in dev.characteristics() if c["uuid"] == WRITE_TO][0]
    dev.write(target["handle"], b"Hello from NexusAI OS")
    print("sent, now:", dev.read(target["handle"]))
```

Write only to a device and a value you know: a write can change its settings. The
last line reads the value back, so it needs one that can also be read.

### 6. Show it in a window

[heart-rate](../../examples/nxtools/heart-rate/main.py) is the pattern to copy:

- `app.idle(step)` calls `step` between frames; it takes waiting values with
  `dev.notification()`, which never waits.
- `connect` and `scan` do wait. The app shows "Looking for the sensor ..." first and
  starts a moment later.
- A value older than 5 seconds is removed, so an old number never looks live.

## Pairing

Many sensors need none. If a call raises `bluetooth.Denied` with 13, the
value needs a paired link. The app can pair:

```python
state = dev.pair()
if state["state"] == "confirm":
    # Show state["digits"] in your window. A person compares them with the
    # sensor and presses yes or no. Never confirm without that person.
    state = dev.confirm(person_said_yes)
print(state)          # {"state": "done", "authenticated": True}
```

`bluetooth.forget(addr)` removes a pairing, `bluetooth.on()` switches the radio
on. Under a site's signed profile an app pairs only sensors the profile lets
staff pair and cannot switch the radio. Or pair once at the device:

```
bt scan 5
bt connect #1
bt pair 0 --by <admin> <password> <code>
bt confirm 0 yes
bt disconnect 0
```

Compare the six digits on both sides before `bt confirm`. For a sensor
that the site's signed profile lists, staff type `bt pair 0` without a sign-in.

## Signed apps

A signed app gets only the rights in its manifest. It needs `bluetooth`
(`bluetooth-manage` too if it pairs or switches the radio), and
`audit-write` for `print`:

```bash
python3 tools/py_app.py sign <folder> ... --caps bluetooth,audit-write
```

## When something goes wrong

| You see | Reason and what to do |
| --- | --- |
| `OSError: 19` | Bluetooth is off, or the image has none: `bt status` |
| `IndexError` in the samples | The sensor was not found: is it on, near, and not connected to a phone or other equipment? |
| `OSError: 110` | No answer within 10 seconds: closer, or scan again (the address may have changed) |
| `OSError: 107` | The sensor closed the connection. Some close a link that stays idle for a few seconds: read or subscribe right after connecting |
| `OSError: 28` | The device holds 8 pairings and has no room for another. Remove one with `bluetooth.forget(addr)`; under a signed profile an Admin does it |
| `OSError: 16` | Another Bluetooth request is running |
| `OSError: 5` | The sensor refused the request |
| `bluetooth.Denied` 13 | Pair the sensor (`dev.pair()`), or give the signed app the right `bluetooth` (`bluetooth-manage` for pairing and the switch) |
| `bluetooth.Denied` 129 | The site's signed profile does not allow this sensor |
| `bluetooth.Denied` 1 | A script written by the agent cannot switch the radio, pair or forget a pairing |

## Good to know

- Up to 2 connections at once. Up to 64 live values wait for your app; older ones are
  dropped.
- Names and values come from the air: check them before you use them.
- The system writes no value to a log. What your app prints or saves is up to you.
- Bluetooth values do not reach the patient monitor screens or their alarms.

## What has been tested

Every sample on this page and both apps run in QEMU with a simulated sensor
(`make test-bt`). On an Orange Pi 5 Plus, scanning, connecting, reading and live
values have run from Python with a Mac acting as the sensor (2026-12-30).
Pairing, writing, phones, watches and the example apps have not run on a board yet.

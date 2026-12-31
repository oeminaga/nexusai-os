# bluetooth

Bluetooth Low Energy, central role: scan for peripherals, connect, and read,
write and subscribe to their GATT characteristics.

Status 2026-12-19: tested in QEMU against a simulated peripheral
(`make test-bt`; since 2026-12-29 also from signed and unsigned apps). On a board,
connect, read and notifications have run against one test sensor, unpaired
(2026-12-30); see
`docs/development/bluetooth.md`.

New to this? [Use Bluetooth from Python](../development/bluetooth-python.md) goes step
by step from the first scan to a window with live values.

## Rules the kernel holds

- Every call raises `OSError(19)` (ENODEV) until Bluetooth is on, and on an
  image built without it. The site's signed management profile switches it on
  (`bluetooth on`, see `docs/development/mdm.md`); on a device without such a
  profile an Admin does it at the console (`bt on --by ...`).
- The script needs the sandbox capability `Bluetooth`: scripts run from
  the console hold it, a signed app needs the `bluetooth` grant in its
  manifest. Without it: `bluetooth.Denied` (errno 13).
- An app may switch the radio, pair and forget a pairing (since 2026-12-30):
  `bluetooth.on()`, `bluetooth.off()`, `Device.pair()`, `Device.confirm(yes)`,
  `Device.passkey(digits)`, `Device.pair_wait()`, `bluetooth.forget(addr)`,
  `bluetooth.bonds()`. These need the capability `BluetoothManage`: scripts run
  from the console hold it, a signed app needs `bluetooth-manage` in its
  manifest. Without it: `bluetooth.Denied` (errno 13).
- `Device.pair()` returns `{"state": ...}`: `done` (with `authenticated`),
  `confirm` or `show` (with `digits`), `ask`, or `failed` (with `reason`). When
  it shows six digits, the app must show them to a person and call
  `confirm(True)` only after that person compared them with the other device.
  The device does not check this: an app that confirms by itself gives up the
  protection against a device in the middle.
- A saved pairing is never replaced by a new one: `forget` it first. Pairing
  can also still be done at the console (`bt pair <c> --by ...`). A value that
  needs a paired link raises `bluetooth.Denied` (errno 13) until then.
- Under a signed policy an app counts as staff, never as the Admin: it pairs
  only a sensor the policy lets staff pair, and `on`, `off` and `forget` raise
  `bluetooth.Denied` with errno 129.
- Not tested with a real radio: app pairing ran against the simulated sensor
  only.
- Where a signed policy is in force (see `docs/development/mdm.md`), a sensor it
  does not allow raises `bluetooth.Denied` with errno 129, for `connect` and for
  every call on the device. `scan` raises the same when the policy has switched
  the radio off.
- A script written by the agent can scan, connect, read, write and take
  notifications (since 2026-12-30), on connections it opened itself; any
  other connection raises `OSError(107)`. On such a connection it can also pair
  and answer the pairing's digits (since 2026-12-30; nobody compares the digits
  then, so the pairing is saved as paired without a code, and where a policy
  needs a code its yes is refused; all refused while a remote model is in use). `on`, `off` and `forget` raise `bluetooth.Denied` (errno 1) for it.
- Not available inside the `tick` of a running voice or model call.

## Functions

| Call | Returns |
| --- | --- |
| `status()` | `{"up": bool, "addr": str, "connections": [{"c", "addr", "encrypted", "authenticated", "mtu"}]}` |
| `scan(seconds=5)` | `[{"addr", "rssi", "name", "connectable"}]`; 1 to 30 seconds. Names come from the air: treat them as untrusted text |
| `connect(addr)` | a `Device`. `addr` is `"aa:bb:cc:dd:ee:ff"` or `"#n"` (n-th result of the last scan). `OSError(110)` after 10 s |

## Device

| Call | Meaning |
| --- | --- |
| `services()` | `[{"start", "end", "uuid"}]`; a 16-bit id is four hex digits, e.g. `"180d"` |
| `characteristics(start=1, end=0xFFFF)` | `[{"handle", "uuid", "props"}]`; `handle` is the value handle, `props` the `PROP_*` bits |
| `descriptors(start, end)` | `[{"handle", "uuid"}]`; `"2902"` is the notification switch |
| `read(handle)` | `bytes`, the whole value (up to 512 bytes) |
| `write(handle, data, response=True)` | write up to 512 bytes; `response=False` sends a write command (no answer, at most MTU - 3 bytes) |
| `subscribe(cccd_handle, notify=True, indicate=False)` | writes the 2902 descriptor |
| `notification()` | `(handle, bytes)` or `None` |
| `wait_notification(timeout=5)` | as above, waiting up to `timeout` seconds |
| `close()` | disconnect; also at the end of a `with` block |

`Device(conn, addr)` attaches to a connection the operator already made
(`conn` is the number `bt status` shows).

Constants: `PROP_READ`, `PROP_WRITE`, `PROP_WRITE_NO_RESPONSE`,
`PROP_NOTIFY`, `PROP_INDICATE`.

Errors: `OSError` with 19 (off / no controller), 16 (busy), 110 (no answer),
107 (no such connection), 28 (no room for another pairing: `forget` one), 22 (bad argument), 5 (the device or controller
refused); `bluetooth.Denied` (a subclass of `OSError`) with 1, 13 or 129.

## Example: read a heart rate sensor

First the radio and the pairing:

- **With a signed profile** (recommended for devices in use): the profile says
  `bluetooth on` and lists the sensor. Nobody signs in at the device. Staff type
  `bt connect <address>` and `bt pair 0` once and compare the six digits.
- **Without one** (development): an Admin types `bt on --by ...`, `bt scan`,
  `bt connect #1` and, if the sensor protects its values, `bt pair 0 --by ...`.

The app then connects by
itself. With the default file-system key, which is new at every start, the
pairing is gone after a restart; a device with a provisioned key keeps it.

```python
import bluetooth

SENSOR = "c0:ff:ee:00:00:01"             # as `bt scan` shows it

with bluetooth.connect(SENSOR) as dev:
    # Find the value by its id: handles differ between products.
    rate = [c for c in dev.characteristics() if c["uuid"] == "2a37"][0]
    # Its notification switch (2902) comes right after it.
    switch = [d for d in dev.descriptors(rate["handle"] + 1, rate["handle"] + 1)
              if d["uuid"] == "2902"][0]
    dev.subscribe(switch["handle"])
    for _ in range(10):
        note = dev.wait_notification(5)  # None after 5 s without a value
        if note and note[0] == rate["handle"]:
            data = note[1]
            wide = data[0] & 1           # bit 0: the rate has two bytes
            print("bpm", data[1] | data[2] << 8 if wide else data[1])
```

If other descriptors stand between the value and its switch, search up to the
handle before the next characteristic. A value without notifications is read
with `dev.read(handle)`.

A signed app needs `bluetooth` in its rights, and `audit-write` or it prints
nothing, not even an error:

```bash
tools/py_app.py sign <folder> ... --caps bluetooth,audit-write
```

At most 64 notifications wait; older ones are dropped. Values are never
written to a log by the kernel; what a script does with them is the
script's responsibility.

# bluetooth

Bluetooth Low Energy, central role: scan for peripherals, connect, and read,
write and subscribe to their GATT characteristics.

Status 2026-12-19: tested in QEMU against a simulated peripheral
(`make test-bt`). No board has a working radio yet; see
`docs/development/bluetooth.md`.

## Rules the kernel holds

- Every call raises `OSError(19)` (ENODEV) until an Admin has switched
  Bluetooth on at the console (`bt on --by ...`), and on an image built
  without Bluetooth.
- The script needs the sandbox capability `Bluetooth`: scripts run from
  the console hold it, a signed app needs the `bluetooth` grant in its
  manifest. Without it: `bluetooth.Denied` (errno 13).
- A script cannot pair, forget a pairing or switch the radio. An Admin
  pairs at the console (`bt pair <c> --by ...`); the script then uses that
  link. A value that needs a paired link raises `bluetooth.Denied`
  (errno 13) until then.
- A script written by the agent gets `bluetooth.Denied` (errno 1) for
  every call.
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
107 (no such connection), 22 (bad argument), 5 (the device or controller
refused); `bluetooth.Denied` (a subclass of `OSError`) with 1 or 13.

## Example

```python
import bluetooth

for d in bluetooth.scan(5):
    print(d["addr"], d["rssi"], d["name"])

with bluetooth.connect("#1") as dev:
    for ch in dev.characteristics():
        print(ch["handle"], ch["uuid"], ch["props"])
    dev.subscribe(7)                 # 2902 descriptor of the characteristic at 6
    note = dev.wait_notification(5)
    if note:
        handle, value = note
        print(handle, value)
```

At most 64 notifications wait; older ones are dropped. Values are never
written to a log by the kernel; what a script does with them is the
script's responsibility.

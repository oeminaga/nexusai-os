# `utime` — MicroPython-compatible time shim (monotonic ticks)

- **Source:** `micropython_port/utime.py`
- **Import:** `import utime`
- **Native FFI:** `_time.ticks_ms` and `_time.sleep_ms` when the kernel provides them (optional imports); pure-Python fallbacks otherwise
- **Category:** System

## Overview

`utime` is a deliberately tiny, deterministic time shim for MicroPython ports.
It provides the MicroPython `ticks_ms`/`ticks_diff` pair that GUI startup
depends on, plus minimal `time()` and `localtime()` placeholders. Per the
module's own comments, it must stay independent from native time backends
during early imports — it intentionally avoids importing `time.py` at module
load. `ticks_ms()` uses the kernel's native monotonic clock (`_time.ticks_ms`,
UCF TIME-001) when available; only on hosts or kernels without that FFI does it
fall back to a software counter that advances 16 per call. There is no RTC binding, so `localtime()`
returns a fixed epoch placeholder regardless of input.

## Constants and module variables

| Name | Value / Type | Meaning |
|---|---|---|
| `_last_ticks_ms` | `int` (module-global, starts at 0) | Internal software tick counter of the fallback path only — advances by 16 per `ticks_ms()` call when `_time.ticks_ms` is absent. Private; listed to explain the fallback. |

No module-level public constants or variables.

## Functions

### `ticks_ms()`
- **Signature:** `ticks_ms()`
- **Parameters:** none
- **Returns:** `int` — kernel monotonic milliseconds (wrapping at 2^30) via `_time.ticks_ms` when available; otherwise a software counter that advances by 16 per call.
- **Errors:** none raised.
- MicroPython-compatible name (CPython has no `ticks_ms`). On the device it is the kernel's real monotonic millisecond clock; the software ticker is only the fallback.

### `ticks_diff(a, b)`
- **Signature:** `ticks_diff(a, b)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | int-convertible | — | First tick value (typically the later one). |
  | `b` | int-convertible | — | Second tick value (typically the earlier one). |

- **Returns:** `int` — signed difference `a - b`, in `[-2^29, 2^29)`.
- **Errors:** none raised.
- Wrap-safe like MicroPython's `ticks_diff`: the difference is taken modulo 2^30 and folded into the signed range.

### `time()`
- **Signature:** `time()`
- **Parameters:** none
- **Returns:** `int` — `ticks_ms() // 1000`: whole seconds of the monotonic clock (seconds since boot on the device, wrapping with the 2^30 ms tick period), NOT seconds since the epoch. Use `time.time()` for wall-clock time.
- **Errors:** none raised.
- Minimal placeholder; this module does not read the wall clock.

### `localtime(_secs=None)`
- **Signature:** `localtime(_secs=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `_secs` | int | `None` | Ignored. Present only for CPython/MicroPython signature compatibility. |

- **Returns:** `tuple` — the fixed 8-tuple `(1970, 1, 1, 0, 0, 0, 3, 1)` (year, month, day, hour, minute, second, weekday, yearday). No real clock is consulted.
- **Errors:** none raised.
- **STUB**-grade placeholder: returns a constant epoch value for ports without an RTC binding; the `_secs` argument has no effect.

### `sleep(seconds)`, `sleep_ms(ms)`, `sleep_us(us)`
- **Signatures:** `sleep(seconds)`, `sleep_ms(ms)`, `sleep_us(us)`
- **Returns:** `None`.
- Same as in `time`: wait through the native `_time.sleep_ms` (2026-12-02; Ctrl-C interrupts, the watchdog stays fed), or busy-wait on `ticks_ms()` on a kernel without it. `sleep` rounds to the nearest millisecond, `sleep_us` rounds up to whole milliseconds.

## Classes

None.

## Example

```python
import utime

t0 = utime.ticks_ms()
# ... do some work ...
t1 = utime.ticks_ms()
elapsed_ticks = utime.ticks_diff(t1, t0)
# Note: on the device these are real monotonic milliseconds. Only without
# the native _time.ticks_ms are they software counter steps (16 per call).
# utime.time() and utime.localtime() have no wall-clock backing.
```

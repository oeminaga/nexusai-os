# `time` — wall-clock time and monotonic ticks for device scripts

- **Source:** `micropython_port/time.py`
- **Import:** `import time`
- **Native FFI:** `_time` (backed by `nexusai_ntp_current_secs()`; defined in `micropython_port/nexusai_mp.c`)
- **Category:** OS control

## Overview

Thin MicroPython shim over the kernel wall clock (UCF TIME-001, `docs/architecture/time-service.md`). `time()` and `localtime()` come from the native `_time` FFI module. The clock is seeded from the board RTC at boot and disciplined by SNTP. It is UTC-only (no timezone support), and `time()` returns 0 while `time_quality() == 'unset'`. `ticks_ms()` is the kernel's **monotonic** millisecond clock (`_time.ticks_ms`), which never steps when the wall clock is corrected. No feature gates or capability checks.

## Constants and module variables

None. (`_soft_ticks` is the internal fallback counter used only when the kernel has no `_time.ticks_ms`; not public API.)

## Functions

### `time()`
- **Signature:** `time()`
- **Parameters:** none.
- **Returns:** `int` — current Unix time in whole seconds. Returns `0` if the NTP wall clock has not synchronized yet.
- **Errors:** none; unsynced clock is reported as the sentinel value 0 rather than raising.
- Re-exported from the native `_time` FFI module; backed by the kernel NTP service.

### `localtime(secs)`
- **Signature:** `localtime([secs])`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `secs` | `int` | current wall-clock time (from `nexusai_ntp_current_secs()`) | Unix seconds to break down |

- **Returns:** `tuple` of 8 ints — `(year, month, mday, hour, min, sec, wday, yday)`.
- **Errors:** none documented; a non-integer argument raises MicroPython's standard type error from the FFI boundary.
- Re-exported from the native `_time` FFI module. Simplified UTC breakdown — no timezone support.

### `ticks_ms()`
- **Signature:** `ticks_ms()`
- **Parameters:** none.
- **Returns:** `int` — kernel monotonic milliseconds since boot, wrapping at 2^30 (MicroPython ticks convention). Use `ticks_diff()` to subtract.
- **Errors:** none.
- Native (`_time.ticks_ms`, UCF TIME-001). A true monotonic clock: NTP or manual wall-clock steps do not move it. Before 2026-09 this was derived from `time()` and stepped with the wall clock.

### `time_quality()`
- **Signature:** `time_quality()`
- **Parameters:** none.
- **Returns:** `str` — one of `'unset'`, `'rtc'`, `'ntp'`, `'manual'`: where the current wall-clock time came from.
- **Errors:** none.
- Calendar-time consumers should refuse or flag results while this is `'unset'` (then `time()` returns 0).

### `ticks_diff(a, b)`
- **Signature:** `ticks_diff(a, b)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `a` | `int` | — | First tick value (as returned by `ticks_ms()`) |
  | `b` | `int` | — | Second tick value |

- **Returns:** `int` — signed difference `a - b` in milliseconds, in `[-2^29, 2^29)`.
- **Errors:** none.
- Pure Python; wrap-safe like MicroPython `ticks_diff`: the difference is taken modulo 2^30 and folded into `[-2^29, 2^29)`, so it stays correct across a `ticks_ms()` wrap.

### `sleep(seconds)`
- **Signature:** `sleep(seconds)`
- **Parameters:** `seconds` — `int` or `float`; rounded to the nearest millisecond.
- **Returns:** `None`.
- Waits through the native `_time.sleep_ms` (2026-12-02): Ctrl-C interrupts it and the watchdog stays fed. On a kernel without that native it busy-waits on `ticks_ms()`.

### `sleep_ms(ms)`
- **Signature:** `sleep_ms(ms)`
- **Parameters:** `ms` — milliseconds (converted with `int()`).
- **Returns:** `None`.

### `sleep_us(us)`
- **Signature:** `sleep_us(us)`
- **Parameters:** `us` — microseconds, rounded UP to whole milliseconds (the resolution is 1 ms).
- **Returns:** `None`.

## Classes

None.

## Example

```python
import time

start = time.ticks_ms()
# ... do some work ...
elapsed_ms = time.ticks_diff(time.ticks_ms(), start)

now = time.time()          # 0 until NTP syncs
y, mo, d, h, mi, s, wday, yday = time.localtime(now)
```

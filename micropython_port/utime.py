# utime -- compatibility shim for MicroPython ports
#
# Keep this module tiny and deterministic.  GUI startup only needs
# `ticks_ms`/`ticks_diff`; avoid importing `time.py` at module load so this
# shim stays independent from native time backends during early imports.

_last_ticks_ms = 0

try:
	from _time import ticks_ms as _native_ticks_ms  # UCF TIME-001 monotonic
except ImportError:
	_native_ticks_ms = None

_TICKS_PERIOD = 1 << 30
_TICKS_HALF = 1 << 29


def ticks_ms():
	global _last_ticks_ms
	if _native_ticks_ms is not None:
		return _native_ticks_ms()
	# Lightweight monotonic software ticker (host / pre-FFI kernels).
	_last_ticks_ms = (_last_ticks_ms + 16) % _TICKS_PERIOD
	return _last_ticks_ms


def ticks_diff(a, b):
	d = (int(a) - int(b)) % _TICKS_PERIOD
	return d - _TICKS_PERIOD if d >= _TICKS_HALF else d


def time():
	return ticks_ms() // 1000


def localtime(_secs=None):
	# Minimal placeholder tuple for ports without RTC binding.
	return (1970, 1, 1, 0, 0, 0, 3, 1)

try:
	from _time import sleep_ms as _sleep_ms  # 2026-12-02
except ImportError:  # kernel built before time.sleep landed
	def _sleep_ms(ms):
		start = ticks_ms()
		while ticks_diff(ticks_ms(), start) < ms:
			pass


def sleep_ms(ms):
	"""Wait ``ms`` milliseconds (Ctrl-C interrupts; the watchdog stays fed)."""
	_sleep_ms(int(ms))


def sleep_us(us):
	"""Wait ``us`` microseconds, rounded up to whole milliseconds."""
	_sleep_ms((int(us) + 999) // 1000)


def sleep(seconds):
	"""Wait ``seconds`` (int or float) - CPython / MicroPython ``time.sleep``."""
	_sleep_ms(int(seconds * 1000 + 0.5))

# time -- NexusAI OS time shim for MicroPython bare-metal (UCF TIME-001)
#
# time()/localtime() come from the kernel wall clock via _time (0 while the
# clock is unset — check time_quality()).  ticks_ms() is the kernel MONOTONIC
# clock (never steps, 1 ms resolution, wraps at 2^30); it used to be derived
# from time()*1000, which was 0 until NTP and had 1 s resolution.
from _time import time, localtime

try:
	from _time import ticks_ms as _ticks_ms, quality as _quality
except ImportError:  # kernel built before the TIME-001 FFI
	_ticks_ms = None
	_quality = None

_TICKS_PERIOD = 1 << 30
_TICKS_HALF = 1 << 29
_QUALITY = ('unset', 'rtc', 'ntp', 'manual')
_soft_ticks = 0


def ticks_ms():
	global _soft_ticks
	if _ticks_ms is not None:
		return _ticks_ms()
	_soft_ticks = (_soft_ticks + 16) % _TICKS_PERIOD
	return _soft_ticks


def ticks_diff(a, b):
	d = (int(a) - int(b)) % _TICKS_PERIOD
	return d - _TICKS_PERIOD if d >= _TICKS_HALF else d


def time_quality():
	if _quality is None:
		return 'unset' if time() == 0 else 'ntp'
	q = _quality()
	return _QUALITY[q] if 0 <= q < len(_QUALITY) else 'unset'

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

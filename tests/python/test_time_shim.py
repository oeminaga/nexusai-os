"""CPython test of micropython_port/time.py against a fake _time (UCF TIME-001).

Run: python3 tests/python/test_time_shim.py
"""
import importlib.util
import pathlib
import sys
import types
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]


def load_time(fake):
    sys.modules["_time"] = fake
    spec = importlib.util.spec_from_file_location("nx_time", ROOT / "micropython_port" / "time.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class TimeShimTest(unittest.TestCase):
    def fake(self, ticks, quality, now):
        m = types.ModuleType("_time")
        m.time = lambda: now
        m.localtime = lambda *a: (1970, 1, 1, 0, 0, 0, 3, 1)
        m.ticks_ms = lambda: ticks
        m.quality = lambda: quality
        return m

    def test_ticks_come_from_kernel_monotonic_not_wall_clock(self):
        t = load_time(self.fake(ticks=123_456, quality=0, now=0))
        self.assertEqual(t.ticks_ms(), 123_456)  # not time()*1000 == 0

    def test_ticks_diff_is_wrap_aware(self):
        t = load_time(self.fake(ticks=0, quality=0, now=0))
        self.assertEqual(t.ticks_diff(5, (1 << 30) - 5), 10)
        self.assertEqual(t.ticks_diff((1 << 30) - 5, 5), -10)

    def test_time_quality_names(self):
        for code, name in [(0, "unset"), (1, "rtc"), (2, "ntp"), (3, "manual"), (9, "unset")]:
            t = load_time(self.fake(ticks=0, quality=code, now=0))
            self.assertEqual(t.time_quality(), name)


if __name__ == "__main__":
    unittest.main()

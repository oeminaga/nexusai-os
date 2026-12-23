"""CPython checks of the hashlib / base64 / audit / webhook device wrappers
and the added math / random / collections names, against fake native modules (2026-12-22).  The device side is
`make test-python-stdlib`."""
import base64 as host_base64
import collections
import hashlib as host_hashlib
import importlib.util
import math
import random
import statistics
import struct
import sys
import types
import unittest
from pathlib import Path
from unittest import mock

MP = Path(__file__).resolve().parents[2] / "micropython_port"


def load(name, **natives):
    fakes = {}
    for mod, attrs in natives.items():
        fakes[mod] = types.ModuleType(mod)
        for key, value in attrs.items():
            setattr(fakes[mod], key, value)
    spec = importlib.util.spec_from_file_location(f"shim_{name}", MP / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    with mock.patch.dict(sys.modules, fakes):
        spec.loader.exec_module(module)
    return module


class Hashlib(unittest.TestCase):
    def setUp(self):
        self.h = load("hashlib", _crypto={"sha256_new": host_hashlib.sha256})

    def test_digest_update_copy(self):
        a = self.h.sha256(b"a")
        b = a.copy()
        a.update(b"bc")
        self.assertEqual(a.hexdigest(), host_hashlib.sha256(b"abc").hexdigest())
        self.assertEqual(b.digest(), host_hashlib.sha256(b"a").digest())

    def test_refusals(self):
        with self.assertRaises(ValueError):
            self.h.new("md5")
        with self.assertRaises(TypeError):
            self.h.sha256("text")


class Base64(unittest.TestCase):
    def test_same_as_cpython(self):
        b = load("base64")
        for data in (b"", b"a", b"\xfb\xff", bytes(range(256))):
            for enc, dec in (("b64encode", "b64decode"), ("urlsafe_b64encode", "urlsafe_b64decode")):
                text = getattr(b, enc)(data)
                self.assertEqual(text, getattr(host_base64, enc)(data))
                self.assertEqual(getattr(b, dec)(text), data)
                self.assertEqual(getattr(b, dec)(text.decode()), data)


class MathNames(unittest.TestCase):
    """_mathx.py against CPython's own math."""

    def setUp(self):
        self.m = load("_mathx")

    def test_integers(self):
        m = self.m
        for a in (0, 1, 2, 12, 97, -18, 2 ** 40, 10 ** 12):
            for b in (0, 1, 18, -35, 2 ** 20):
                self.assertEqual(m.gcd(a, b), math.gcd(a, b))
                self.assertEqual(m.lcm(a, b), math.lcm(a, b))
        self.assertEqual((m.gcd(), m.lcm(), m.gcd(12, 18, 27)), (0, 1, 3))
        for n in list(range(200)) + [10 ** 18 - 1, 10 ** 18, 2 ** 62 - 1]:
            self.assertEqual(m.isqrt(n), math.isqrt(n))
        for n in range(12):
            for k in range(14):
                self.assertEqual(m.comb(n, k), math.comb(n, k))
                self.assertEqual(m.perm(n, k), math.perm(n, k))
        self.assertEqual(m.comb(60, 30), math.comb(60, 30))
        self.assertEqual((m.perm(5), m.prod([2, 3], start=4)), (120, 24))
        for bad in (lambda: m.gcd(1.5), lambda: m.isqrt(2.0)):
            self.assertRaises(TypeError, bad)
        for bad in (lambda: m.isqrt(-1), lambda: m.comb(-1, 2)):
            self.assertRaises(ValueError, bad)

    def test_floats(self):
        m = self.m
        self.assertAlmostEqual(m.hypot(3, 4), 5)
        self.assertAlmostEqual(m.hypot(3e200, 4e200) / 5e200, 1)
        self.assertEqual((m.hypot(), m.hypot(0, 0), m.hypot(math.nan, math.inf)), (0, 0, math.inf))
        self.assertAlmostEqual(m.dist((1, 2, 3), (4, 6, 3)), 5)
        self.assertRaises(ValueError, m.dist, (1,), (1, 2))
        self.assertEqual(m.fsum([1e16, 1, -1e16]), 1)
        for x in (-27, 0.001, 8, 1e30):
            self.assertAlmostEqual(m.cbrt(x) / math.cbrt(x), 1)
        self.assertEqual((m.cbrt(0), m.exp2(5)), (0, 32))
        for x in (1e-20, 1e-6, 0.5, 100):
            self.assertAlmostEqual(m.log1p(x) / math.log1p(x), 1)


class RandomNames(unittest.TestCase):
    def setUp(self):
        self.r = load("_randomx")
        random.seed(3)

    def test_draws(self):
        r = self.r
        x = list(range(30))
        r.shuffle(x)
        self.assertNotEqual(x, sorted(x))
        self.assertEqual(sorted(x), list(range(30)))
        self.assertEqual(len(set(r.sample(range(50), 20))), 20)
        self.assertRaises(ValueError, r.sample, [1, 2], 3)
        self.assertEqual(set(r.choices("abc", [0, 1, 0], k=50)), {"b"})
        got = r.choices("ab", weights=[1, 3], k=8000)
        self.assertAlmostEqual(got.count("b") / 8000, 0.75, delta=0.03)
        self.assertRaises(ValueError, r.choices, "ab", [0, 0])
        self.assertRaises(ValueError, r.choices, "ab", [1])
        self.assertEqual(len(r.randbytes(9)), 9)

    def test_distributions(self):
        r = self.r
        g = [r.gauss(5, 2) for _ in range(20000)]
        self.assertAlmostEqual(statistics.fmean(g), 5, delta=0.1)
        self.assertAlmostEqual(statistics.stdev(g), 2, delta=0.1)
        self.assertAlmostEqual(statistics.fmean(r.expovariate(4) for _ in range(20000)), 0.25, delta=0.02)
        t = [r.triangular(0, 10, 2) for _ in range(20000)]
        self.assertTrue(0 <= min(t) and max(t) <= 10)
        self.assertAlmostEqual(statistics.fmean(t), 4, delta=0.1)


class CollectionsNames(unittest.TestCase):
    def setUp(self):
        self.c = load("_collectionsx")

    def test_defaultdict(self):
        d = self.c.defaultdict(list, {"a": [1]})
        d["a"].append(2)
        d["b"].append(3)
        self.assertEqual(d, {"a": [1, 2], "b": [3]})
        self.assertIsNone(d.get("zz"))
        self.assertEqual(d.copy()["new"], [])
        self.assertNotIn("new", d)
        with self.assertRaises(KeyError):
            self.c.defaultdict()["x"]
        self.assertRaises(TypeError, self.c.defaultdict, 3)

    def test_counter(self):
        mine, theirs = self.c.Counter("abracadabra"), collections.Counter("abracadabra")
        self.assertEqual(dict(mine), dict(theirs))
        self.assertEqual(mine.most_common(1), [("a", 5)])
        self.assertEqual((mine["zz"], "zz" in mine, mine.total()), (0, False, 11))
        mine.update({"a": 1}, b=2)
        mine.subtract("c")
        theirs.update({"a": 1}, b=2)
        theirs.subtract("c")
        self.assertEqual(dict(mine), dict(theirs))
        self.assertEqual(sorted(mine.elements()), sorted(theirs.elements()))
        other = "aab"
        self.assertEqual(dict(mine + self.c.Counter(other)), dict(theirs + collections.Counter(other)))
        self.assertEqual(dict(mine - self.c.Counter(other)), dict(theirs - collections.Counter(other)))


class Audit(unittest.TestCase):
    def test_log(self):
        rows = []
        a = load("audit", _audit={"log": lambda *r: rows.append(r)})
        a.log("agent_tool_run", "x", ok=False)
        a.log("agent_tool_rejected: size", "x")
        self.assertEqual(rows, [("agent_tool_run", "x", 0), ("agent_tool_rejected: size", "x", 1)])
        with self.assertRaises(ValueError):
            a.log("login", "x")
        with self.assertRaises(ValueError):
            a.log("agent_request", "x" * 257)

    def test_export(self):
        raw = struct.pack("<IIIBBxx", 5, 1, 9, 19, 2)
        self.assertEqual(load("audit", _audit={"export": lambda n: raw}).export(),
                         [{"tick": 5, "user_id": 1, "data_hash": 9, "action": 19, "result": "denied"}])
        self.assertIsNone(load("audit", _audit={"export": lambda n: None}).export())


class Webhook(unittest.TestCase):
    def test_send(self):
        sent = []
        w = load("webhook", _webhook={"send": lambda *a: sent.append(a) or -1, "register": lambda i, u: 0})
        self.assertIs(w.register(1, "https://example.org"), True)
        self.assertIs(w.send(1, "door", {"a": 1}), False)
        self.assertEqual(sent, [(1, b"door", b'{"a": 1}', 0)])


if __name__ == "__main__":
    unittest.main()

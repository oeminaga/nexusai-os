"""app.profile: the host tool against the device's cases, and the device module
`app` against a stand-in for the kernel (2026-12-25)."""
import importlib.util
import pathlib
import sys
import types
import unittest
from unittest import mock

REPO = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "tools"))
import app_profile  # noqa: E402

CASES = REPO / "tests/fixtures/app_profile"


class ToolTests(unittest.TestCase):
    def test_cases_match_the_device(self):
        lines = (CASES / "expected.txt").read_text().splitlines()
        self.assertGreater(len(lines), 20)
        for line in lines:
            case, want = line.split("|", 1)
            data = (CASES / f"{case}.profile").read_bytes()
            try:
                got = "ok " + app_profile.describe(app_profile.parse(data, "ward"))
            except app_profile.Bad as e:
                got = str(e)
            self.assertEqual(got, want, case)
            if case != "bad-large":
                for how, other in (("with CRLF", data.replace(b"\n", b"\r\n")),
                                   ("without the last line end", data.rstrip(b"\n"))):
                    try:
                        app_profile.parse(other, "ward")
                        ok = True
                    except app_profile.Bad:
                        ok = False
                    self.assertEqual(ok, want.startswith("ok"), f"{case} {how}")


class ModuleTests(unittest.TestCase):
    def load(self, answer):
        calls = []

        def call(op, data):
            calls.append((op, bytes(data)))
            if isinstance(answer, int):
                raise OSError(answer)
            return answer
        spec = importlib.util.spec_from_file_location("app_shim", REPO / "micropython_port/app.py")
        module = importlib.util.module_from_spec(spec)
        with mock.patch.dict(sys.modules, {"_app": types.SimpleNamespace(call=call)}):
            spec.loader.exec_module(module)
        return module, calls

    def test_a_restored_state_always_has_its_time(self):
        raw = (1798207380).to_bytes(8, "little") + (300).to_bytes(8, "little") + b'{"bed": 2}'
        old = self.load(raw)[0].restore()
        self.assertEqual((old.state, old.when), ({"bed": 2}, "2026-12-25 14:03:00 UTC, 5 min ago"))
        unknown = bytes(8) + b"\xff" * 8 + b"[]"
        old = self.load(unknown)[0].restore()
        self.assertEqual((old.state, old.saved_at, old.age, old.when), ([], None, None, "at an unknown time"))

    def test_nothing_kept(self):
        self.assertIsNone(self.load(b"")[0].restore())
        app = self.load(19)[0]
        self.assertIsNone(app.restore())
        with self.assertRaisesRegex(app.NotKept, "app run"):
            app.save(1)
        app = self.load(27)[0]
        with self.assertRaisesRegex(app.NotKept, "larger"):
            app.save(1)

    def test_save_sends_json(self):
        app, calls = self.load(b"")
        app.save({"a": [1, None]})
        app.alive()
        app.forget()
        self.assertEqual(calls, [(0, b'{"a": [1, null]}'), (2, b""), (3, b"")])


if __name__ == "__main__":
    unittest.main()

"""app.profile: the host tool against the device's cases, and the device module
`app` against a stand-in for the kernel (2026-12-25)."""
import contextlib
import importlib.util
import io
import pathlib
import sys
import tempfile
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


class MainsTests(unittest.TestCase):
    """`_appmains`, the entries of app.profile, on the device's own asyncio with
    a stand-in for the kernel and seconds of 10 ms."""

    def run_app(self, lines, **modules):
        self.alive = 0

        def call(op, data=b""):
            if op == 2:
                self.alive += 1
            return lines.encode() if op == 4 else b""
        fake = {"_app": types.SimpleNamespace(call=call)}
        with mock.patch.dict(sys.modules, fake):
            for name, path in (("asyncio", "asyncio"), ("_appmains", "_appmains"), ("app", "app")):
                spec = importlib.util.spec_from_file_location(name, REPO / f"micropython_port/{path}.py")
                sys.modules[name] = importlib.util.module_from_spec(spec)
                spec.loader.exec_module(sys.modules[name])
            for name, source in modules.items():
                sys.modules[name] = types.ModuleType(name)
                exec("import asyncio, app\n" + source, sys.modules[name].__dict__)
            sys.modules["_appmains"]._SECOND = 10
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                try:
                    sys.modules["_appmains"].run()
                    self.error = None
                except Exception as e:
                    self.error = e
            self.modules = {name: sys.modules[name] for name in modules}
        return out.getvalue()

    FOREVER = "async def main():\n while True: await asyncio.sleep(0.01)\n"

    def test_the_end_of_an_entry_without_a_rule_ends_the_app(self):
        other = ("closed = 0\nasync def main():\n global closed\n try:\n"
                 "  await asyncio.Queue().get()\n finally:\n  closed = 1\n")
        self.run_app("a app\nb app", a="async def main():\n await asyncio.sleep(0.03)\n", b=other)
        self.assertIsNone(self.error)
        self.assertEqual(self.modules["b"].closed, 1)

    def test_an_error_is_not_hidden_by_an_entry_that_runs_on(self):
        self.run_app("a app\nb app", a=self.FOREVER,
                     b="async def main():\n await asyncio.sleep(0.03)\n raise ValueError('b broke')\n")
        self.assertEqual(str(self.error), "b broke")

    def test_restart_leaves_the_others_alone_and_no_task_behind(self):
        steady = "starts = 0\nasync def main():\n global starts\n starts += 1\n await asyncio.sleep(0.6)\n"
        flaky = ("starts = 0\nhelpers = most = 0\n"
                 "async def helper():\n global helpers, most\n helpers += 1\n most = max(most, helpers)\n try:\n"
                 "  while True: await asyncio.sleep(0.005)\n finally:\n  helpers -= 1\n"
                 "async def nest():\n asyncio.create_task(helper())\n await asyncio.Queue().get()\n"
                 "async def main():\n global starts\n starts += 1\n asyncio.create_task(nest())\n"
                 " await asyncio.sleep(0.02)\n raise ValueError('flaky')\n")
        out = self.run_app("steady app\nflaky restart", steady=steady, flaky=flaky)
        self.assertIsNone(self.error)
        self.assertIn("starts again in 5 s", out)
        self.assertIn("starts again in 10 s", out)
        self.assertEqual(self.modules["steady"].starts, 1)
        self.assertGreater(self.modules["flaky"].starts, 2)
        self.assertEqual((self.modules["flaky"].helpers, self.modules["flaky"].most), (0, 1))

    def test_stop_and_the_end_of_all(self):
        brief = "async def main():\n pass\n"
        out = self.run_app("a stop\nb stop", a=brief, b=brief)
        self.assertIsNone(self.error)
        self.assertIn("app: main a ended", out)
        self.run_app("a stop\nb stop", a="async def main():\n raise ValueError('gone')\n", b=brief)
        self.assertEqual(str(self.error), "gone")

    def test_one_entry_cannot_hide_a_stuck_one(self):
        timer = "async def main():\n for _ in range(20):\n  app.alive()\n  await asyncio.sleep(0.005)\n"
        self.run_app("a app\nb app", a=timer, b=self.FOREVER)
        self.assertEqual(self.alive, 0)
        # From a task the entry started it counts too.
        nested = ("async def tell():\n while True:\n  app.alive()\n  await asyncio.sleep(0.005)\n"
                  "async def main():\n asyncio.create_task(tell())\n await asyncio.Queue().get()\n")
        self.run_app("a app\nb app", a=timer, b=nested)
        self.assertGreater(self.alive, 5)
        # One that has ended is not waited for.
        self.run_app("a app\nb stop", a=timer, b="async def main():\n pass\n")
        self.assertGreater(self.alive, 5)

    def test_waiting_for_a_restart_is_no_hang(self):
        self.run_app("a restart\nb app", a="async def main():\n pass\n",
                     b="async def main():\n app.alive()\n await asyncio.sleep(0.03)\n")
        self.assertEqual(self.alive, 1)
        once = "n = 0\nasync def main():\n global n\n n += 1\n if n == 2: raise SystemExit\n"
        with self.assertRaises(SystemExit):
            self.run_app("a restart", a=once)
        self.assertEqual(self.alive, 5)

    def test_mistakes_are_named(self):
        self.run_app("a app", a="")
        self.assertIn("no `async def main()` in a.py", str(self.error))
        self.run_app("a app", a="def main(): pass\n")
        self.assertIn("must be `async def main()`", str(self.error))
        self.run_app("a restart", a=(
            "async def deaf():\n while True:\n  try: await asyncio.sleep(0.001)\n  except BaseException: pass\n"
            "async def main():\n asyncio.create_task(deaf())\n await asyncio.sleep(0.01)\n"))
        self.assertIn("does not stop when cancelled", str(self.error))


class FolderTests(unittest.TestCase):
    def test_every_entry_needs_its_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = pathlib.Path(tmp) / "ward"
            folder.mkdir()
            (folder / "app.profile").write_text("nxapp 1\nname ward\nversion 1\nmain a\nend\n")
            (folder / "main.py").touch()
            with self.assertRaisesRegex(app_profile.Bad, "line 4: main: there is no a.py"):
                app_profile.check_folder(folder)
            (folder / "a.py").touch()
            (folder / "helper.py").touch()
            self.assertIn("main=a/app", app_profile.check_folder(folder))
            self.assertEqual(app_profile.code_files(folder), ["a.py", "helper.py"])
            (folder / "app.profile").write_text("nxapp 1\nname ward\nversion 1\nend\n")
            self.assertEqual(app_profile.code_files(folder), [])


if __name__ == "__main__":
    unittest.main()

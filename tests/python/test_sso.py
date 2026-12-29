"""CPython checks of micropython_port/sso.py against a fake server and screen
(2026-12-29).  The device side is `make test-app-sso`."""
import base64
import importlib.util
import json
import sys
import time
import types
import unittest
from pathlib import Path
from unittest import mock

SRC = Path(__file__).resolve().parents[2] / "micropython_port" / "sso.py"
ISS = "https://login.example.org"
CLAIMS = {"iss": ISS, "aud": "app", "sub": "u1", "name": "Ada \x1b[2JLovelace", "email": "ada@example.org",
          "groups": ["ward-3", "nurses"], "exp": time.time() + 300}
WAIT, SLOW = (400, {"error": "authorization_pending"}), (400, {"error": "slow_down"})


def token(**over):
    body = json.dumps({**CLAIMS, **over}).encode()
    return "x." + base64.urlsafe_b64encode(body).decode().rstrip("=") + ".y"


def good(**over):
    return 200, {"id_token": token(**over), "access_token": "SECRET"}


class SignIn(unittest.TestCase):
    def go(self, answers, keys=(), server=None, start=None, clock=None, **kw):
        """Run sign_in; `answers` = what the token endpoint says, in order."""
        self.asked, self.now, self.shown, self.codes = [], 0, [], []
        keys, answers = list(keys), list(answers)
        conf = {"issuer": ISS, "device_authorization_endpoint": ISS + "/dev", "token_endpoint": ISS + "/tok",
                **(server or {})}
        first = start or (200, {"device_code": "d c&1", "user_code": "WDJB-MJHT", "interval": 5, "expires_in": 60,
                                "verification_uri": ISS + "/go", "verification_uri_complete": ISS + "/go?c=1"})

        def ask(url, form):
            self.asked.append((self.now, url, form))
            if url.endswith("/openid-configuration"):
                got = 200, conf
            elif url.endswith("/dev"):
                got = first
            else:
                got = answers.pop(0) if len(answers) > 1 else answers[0]
            if isinstance(got, Exception):
                raise got
            return got[0], got[1] if isinstance(got[1], bytes) else json.dumps(got[1]).encode()

        def idle(ms, *_):
            self.now += ms

        gui = types.ModuleType("_gui")
        for name in ("begin_frame", "end_frame", "clear", "keys_at_open"):
            setattr(gui, name, lambda *a: None)
        gui.screen_w, gui.screen_h = lambda: 1280, lambda: 720
        gui.text_width = lambda t, s: len(t) * 8 * s
        gui.draw_text = lambda x, y, t, *a: self.shown.append(t)
        gui.draw_barcode = lambda x, y, w, h, f, d: self.codes.append((f, d))
        gui.pop_key = lambda: keys.pop(0) if keys else None
        gui.idle_wait = idle
        sso = types.ModuleType("_sso")
        sso.ask = ask
        spec = importlib.util.spec_from_file_location("sso_under_test", SRC)
        mod = importlib.util.module_from_spec(spec)
        clock_mod = types.SimpleNamespace(time=clock or time.time, ticks_ms=lambda: self.now,
                                          ticks_diff=lambda a, b: a - b)
        with mock.patch.dict(sys.modules, {"_gui": gui, "_sso": sso}):
            spec.loader.exec_module(mod)
            mod.time = clock_mod
            self.Error = mod.Error
            try:
                return mod.sign_in(ISS, "app", **kw)
            except mod.Error as e:
                return "Error: " + str(e)

    def test_signed_in(self):
        u = self.go([WAIT, SLOW, good()])
        self.assertEqual((u.name, u.email, u.subject), ("Ada [2JLovelace", "ada@example.org", "u1"))
        self.assertEqual(u.groups, ["ward-3", "nurses"])
        self.assertNotIn("Ada", repr(u))
        self.assertEqual([t for t, url, _ in self.asked if url.endswith("/tok")], [5000, 10000, 20000])
        self.assertEqual(self.asked[1][2], "client_id=app&scope=openid%20profile%20email")
        self.assertIn("device_code=d%20c%261", self.asked[2][2])
        self.assertEqual(self.codes, [("qr", ISS + "/go?c=1")])
        self.assertIn("Code: WDJB-MJHT", self.shown)

    def test_none(self):
        self.assertIsNone(self.go([(400, {"error": "access_denied"})]))
        self.assertIsNone(self.go([(400, {"error": "expired_token"})]))
        self.assertIsNone(self.go([WAIT]))
        self.assertLessEqual(self.now, 60000)
        self.assertIsNone(self.go([WAIT], keys=[(30, True), (1, False), (1, True)]))
        self.assertEqual(self.now, 0)

    def test_token_for_somebody_else(self):
        for over in ({"iss": ISS + "/x"}, {"aud": "other"}, {"aud": ["app", "b"]}, {"azp": "b"}, {"sub": ""},
                     {"aud": ["app", "b"], "azp": "b"}, {"exp": time.time() - 1}, {"exp": "9"}, {"sub": None}):
            self.assertIn("not for this app", self.go([good(**over)]), over)
        self.assertEqual(self.go([good(aud=["app"])]).subject, "u1")
        self.assertEqual(self.go([good(aud=["app", "b"], azp="app")]).subject, "u1")
        for bad in (None, 7, "", "a", "a.b", "a.!!.c", "a.W10.c"):
            self.assertIn("not for this app", self.go([(200, {"id_token": bad})]), bad)

    def test_little_said(self):
        u = self.go([good(name=None, email=5, groups="one", preferred_username="ada")])
        self.assertEqual((u.name, u.email, u.groups), ("ada", "", ["one"]))
        self.assertEqual(self.go([good(groups=[1, "a"])]).groups, ["a"])

    def test_network(self):
        gap = OSError("no connection to the server")
        self.assertEqual(self.go([gap, gap, WAIT, gap, good()]).subject, "u1")
        self.assertEqual(self.go([gap]), "Error: no connection to the server")

    def test_bad_servers(self):
        self.assertIn("exactly this address", self.go([WAIT], server={"issuer": ISS + "/"}))
        self.assertIn("device flow", self.go([WAIT], server={"device_authorization_endpoint": None}))
        self.assertIn("refused this app: invalid_client", self.go([WAIT], start=(401, {"error": "invalid_client"})))
        self.assertIn("no usable answer (502)", self.go([(502, b"<html>")]))
        self.assertIn("no usable answer (200)", self.go([(200, b"[1]")]))
        self.assertIn("refused: invalid_grant", self.go([(400, {"error": "invalid_grant"})]))
        for url in ("http://a/b", None, "https://a/\n"):
            start = 200, {"device_code": "d", "user_code": "A", "verification_uri": url}
            self.assertIn("no usable address", self.go([WAIT], start=start))
        start = 200, {"device_code": "d", "verification_uri": ISS}
        self.assertIn("no usable code", self.go([WAIT], start=start))

    def test_clock(self):
        self.assertIn("clock", self.go([good()], clock=lambda: 0))
        self.assertEqual(self.asked, [])


if __name__ == "__main__":
    unittest.main()

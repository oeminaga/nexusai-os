"""results.py against a fake `_medchan` (2026-12-24, app medical access)."""
import os
import sys
import types
import unittest

PORT = os.path.join(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))), "micropython_port")


def flat(*recs):
    return "\x1e".join("\x1f".join("%s=%s" % kv for kv in r) for r in recs).encode()


class Results(unittest.TestCase):
    def setUp(self):
        self.calls = []
        self.reply = b""
        self.redrawn = []
        fake = types.ModuleType("_medchan")

        def proto(op, data):
            self.calls.append((op, data))
            if isinstance(self.reply, BaseException):
                raise self.reply
            return self.reply

        fake.proto = proto
        gui = types.ModuleType("gui")
        gui._current_app = types.SimpleNamespace(invalidate=lambda: self.redrawn.append(1))
        self.gui = gui
        saved = {n: sys.modules.pop(n, None) for n in ("_medchan", "medchan", "results", "gui")}
        self.addCleanup(lambda: [sys.modules.pop(n, None) for n in saved]
                        + [sys.modules.__setitem__(n, m) for n, m in saved.items() if m])
        sys.modules["_medchan"] = fake
        sys.modules["gui"] = gui
        sys.path.insert(0, PORT)
        self.addCleanup(sys.path.remove, PORT)
        import results
        self.results = results

    def send(self, **changed):
        args = dict(server="ehr", patient="12345", family="ZEBRANAME", birth="1980-01-31",
                    device="ab12cd34ef56", readings=[4, 7])
        args.update(changed)
        return self.results.send(args.pop("server"), **args)

    def test_what_is_offered(self):
        self.reply = flat(
            [("t", "device"), ("device", "ab12cd34ef56"), ("label", "cart 7")],
            [("t", "reading"), ("n", 4), ("name", "SpO2"), ("value", "97 %"),
             ("at", "2026-12-24T10:42:00Z"), ("stamped", 1)],
            [("t", "left"), ("reason", "older than 15 minutes"), ("count", 2)],
            [("t", "device"), ("device", "001122334455"), ("label", "scale")])
        a, b = self.results.offered("ehr")
        self.assertEqual(self.calls, [(13, b"ehr")])
        self.assertEqual((a.device, a.label, a.left_out),
                         ("ab12cd34ef56", "cart 7", [("older than 15 minutes", 2)]))
        r, = a.readings
        self.assertEqual((r.n, r.name, r.value, r.at, r.stamped),
                         (4, "SpO2", "97 %", "2026-12-24T10:42:00Z", True))
        self.assertEqual((b.label, b.readings, b.left_out), ("scale", [], []))
        for x in (a, r):
            self.assertNotIn("97", repr(x))
        self.reply = b""
        self.assertEqual(self.results.offered("ehr"), [])

    def test_a_send_asks_a_person_unless_told_otherwise(self):
        self.reply = flat([("t", "sent"), ("outcome", "accepted"), ("reference", "NX1"), ("why", "")])
        out = self.send()
        want = "ehr\x1f%s\x1f12345\x1fZEBRANAME\x1f1980-01-31\x1fab12cd34ef56\x1f4\x1f7"
        self.assertEqual(self.calls, [(14, (want % "confirm").encode())])
        self.assertEqual((out.outcome, out.reference, out.why, out.n), ("accepted", "NX1", "", None))
        self.send(unattended=True)
        self.assertEqual(self.calls[1], (14, (want % "unattended").encode()))
        self.send(unattended=False)
        self.assertEqual(self.calls[2], self.calls[0])
        for odd in ("no", 1, 0, None):
            with self.assertRaises(ValueError):
                self.send(unattended=odd)

    def test_outcomes(self):
        for outcome in ("accepted", "refused", "not-sent", "unknown"):
            self.reply = flat([("t", "sent"), ("outcome", outcome), ("reference", ""), ("why", "w"), ("n", 3)])
            out = self.send()
            self.assertEqual((out.outcome, out.why, out.n), (outcome, "w", 3))
        # What it does not understand may have been sent.
        for reply in (b"", flat([("t", "sent"), ("outcome", "fine")]), flat([("t", "new")])):
            self.reply = reply
            self.assertEqual(self.send().outcome, "unknown")

    def test_no_memory_for_the_answer_is_unknown(self):
        self.reply = MemoryError()
        out = self.send()
        self.assertEqual((out.outcome, out.n), ("unknown", None))
        self.assertEqual((len(self.calls), len(self.redrawn)), (1, 1))
        # Nothing can have been sent by the others.
        for call in (lambda: self.results.offered("ehr"), self.results.unconfirmed):
            with self.assertRaises(MemoryError):
                call()

    def test_refusals(self):
        r = self.results
        for kind, exc in (("not-allowed", r.NotAllowed), ("not-offered", r.NotOffered)):
            self.reply = flat([("t", "none"), ("kind", kind), ("reason", "why (next step)")])
            for call in (self.send, lambda: r.offered("ehr"), r.unconfirmed):
                with self.assertRaises(exc) as e:
                    call()
                self.assertEqual(str(e.exception), "why (next step)")
        for error in (OSError(19), RuntimeError("busy")):
            self.reply = error
            for call in (self.send, lambda: r.offered("ehr"), r.unconfirmed):
                with self.assertRaises(r.NotAllowed):
                    call()

    def test_unusable_arguments_never_reach_the_device(self):
        bad = [dict(birth=b) for b in ("19800131", "31.01.1980", "1980-1-31", "1980-13-01", "1980-02-30",
                                       "1981-02-29", "1980-01-31 ", "1980-01-3a", "", None, 1980)]
        bad += [dict(readings=r) for r in ([], None, "4", [4, 4], [-1], ["4"], [4.0], [True], 4)]
        bad += [{k: v} for k in ("server", "patient", "family", "device")
                for v in ("", " ", None, 7, "a\x1fb", "a\nb", "a\x85", "x" * 200)]
        for changed in bad:
            with self.assertRaises(ValueError) as e:
                self.send(**changed)
            self.assertNotIn("ZEBRANAME", str(e.exception))
        self.assertEqual(self.calls, [])
        self.reply = flat([("t", "sent"), ("outcome", "accepted")])
        self.send(birth="1980-02-29", readings=(4,))
        self.assertEqual(len(self.calls), 1)

    def test_the_app_draws_itself_again(self):
        self.reply = flat([("t", "sent"), ("outcome", "accepted")])
        self.send()
        self.assertEqual(len(self.redrawn), 1)
        self.reply = flat([("t", "none"), ("kind", "not-allowed"), ("reason", "x")])
        with self.assertRaises(self.results.NotAllowed):
            self.send()
        self.assertEqual(len(self.redrawn), 2)
        self.gui._current_app = None
        self.reply = flat([("t", "sent"), ("outcome", "accepted")])
        self.send()
        del sys.modules["gui"]
        self.send()

    def test_how_many_are_unconfirmed(self):
        self.reply = flat([("t", "unconfirmed"), ("n", 2)])
        self.assertEqual(self.results.unconfirmed(), 2)
        self.assertEqual(self.calls, [(15, b"")])


if __name__ == "__main__":
    unittest.main()

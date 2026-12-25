"""records.py against a fake `_medchan` (2026-12-24, app medical access)."""
import os
import sys
import types
import unittest

PORT = os.path.join(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))), "micropython_port")

QUESTION = "Last potassium of ZEBRANAME, born 1980-01-31?"


def flat(*recs):
    return "\x1e".join("\x1f".join("%s=%s" % kv for kv in r) for r in recs).encode()


class Records(unittest.TestCase):
    def setUp(self):
        self.calls = []
        self.reply = b""
        fake = types.ModuleType("_medchan")

        def proto(op, data):
            self.calls.append((op, data))
            if isinstance(self.reply, Exception):
                raise self.reply
            return self.reply

        fake.proto = proto
        saved = {n: sys.modules.pop(n, None) for n in ("_medchan", "medchan", "records")}
        self.addCleanup(lambda: [sys.modules.pop(n, None) for n in saved]
                        + [sys.modules.__setitem__(n, m) for n, m in saved.items() if m])
        sys.modules["_medchan"] = fake
        sys.path.insert(0, PORT)
        self.addCleanup(sys.path.remove, PORT)
        import records
        self.records = records

    def test_an_answer_and_what_it_rests_on(self):
        self.reply = flat([("t", "answer"), ("by", "model"), ("text", "Potassium is 4.10 mmol/L."),
                           ("patient", "id=p1  family=ZEBRANAME")],
                          [("t", "record"), ("text", "id=o1  Potassium  value=4.10 mmol/L")],
                          [("t", "note"), ("text", "read: Patient, Observation")],
                          [("t", "note"), ("text", "ranges=for adults")])
        a = self.records.ask(QUESTION, server="ehr")
        self.assertEqual(self.calls, [(12, ("ehr\x1f" + QUESTION).encode())])
        self.assertEqual((a.answer, a.by, a.patient),
                         ("Potassium is 4.10 mmol/L.", "model", "id=p1  family=ZEBRANAME"))
        self.assertEqual(a.records, ["id=o1  Potassium  value=4.10 mmol/L"])
        self.assertEqual(a.notes, ["read: Patient, Observation", "ranges=for adults"])
        for text in (repr(a), str(a), "%s" % a):
            self.assertNotIn("ZEBRANAME", text)
            self.assertNotIn("4.10", text)

    def test_no_answer(self):
        self.reply = flat([("t", "answer")], [("t", "note"), ("text", "no such patient on that server")])
        a = self.records.ask(QUESTION, "ehr")
        self.assertEqual((a.answer, a.by, a.patient, a.records), (None, None, None, []))
        self.assertEqual(a.notes, ["no such patient on that server"])

    def test_refusals(self):
        r = self.records
        for kind, exc in (("not-allowed", r.NotAllowed), ("unavailable", r.Unavailable),
                          ("cancelled", KeyboardInterrupt), ("something new", r.Unavailable)):
            self.reply = flat([("t", "none"), ("kind", kind), ("reason", "why (next step)")])
            with self.assertRaises(exc) as e:
                r.ask(QUESTION, "ehr")
            if exc is not KeyboardInterrupt:
                self.assertEqual(str(e.exception), "why (next step)")
        for error in (RuntimeError("busy - x"), OSError(19)):
            self.reply = error
            with self.assertRaises(r.Unavailable):
                r.ask(QUESTION, "ehr")

    def test_a_bad_question_is_not_sent_and_not_repeated(self):
        for q, s in (("", "ehr"), (" ", "ehr"), (None, "ehr"), (7, "ehr"), (QUESTION, ""), (QUESTION, None),
                     (QUESTION + "\nx", "ehr"), (QUESTION + "\x1fx", "ehr"), (QUESTION, "ehr\x1fx"),
                     (QUESTION + "\x85", "ehr"), (QUESTION * 40, "ehr")):
            with self.assertRaises(ValueError) as e:
                self.records.ask(q, s)
            self.assertNotIn("ZEBRANAME", str(e.exception))
        self.assertEqual(self.calls, [])


if __name__ == "__main__":
    unittest.main()

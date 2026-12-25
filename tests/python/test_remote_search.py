"""fhir.remote_* and hl7.remote_patients against a fake `_medchan`
(2026-12-24): a refusal says what the app needs."""
import os
import sys
import types
import unittest

PORT = os.path.join(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))), "micropython_port")
MODULES = ("_medchan", "medchan", "_fhir", "fhir", "_hl7", "hl7")


class RemoteSearch(unittest.TestCase):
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
        saved = {n: sys.modules.pop(n, None) for n in MODULES}
        self.addCleanup(lambda: [sys.modules.pop(n, None) for n in saved]
                        + [sys.modules.__setitem__(n, m) for n, m in saved.items() if m])
        sys.modules["_medchan"] = fake
        for n in ("_fhir", "_hl7"):
            sys.modules[n] = types.ModuleType(n)
        sys.path.insert(0, PORT)
        self.addCleanup(sys.path.remove, PORT)
        import fhir
        import hl7
        self.every = (lambda: fhir.remote_search("ehr", "Patient", {"family": "ZEBRANAME"}),
                      lambda: fhir.remote_read("ehr", "Patient", "p1"),
                      lambda: fhir.remote_next("ehr"),
                      lambda: hl7.remote_patients("mpi", family="ZEBRANAME"))
        self.fhir, self.hl7 = fhir, hl7

    def test_refused(self):
        why = "app ward may not do this at ehr (an Admin: medical app allow ward search server=ehr)"
        self.reply = ("t=none\x1fkind=not-allowed\x1freason=" + why).encode()
        for call in self.every:
            with self.assertRaises(OSError) as e:
                call()
            self.assertEqual(e.exception.args, (1, why))

    def test_other_failures_are_as_before(self):
        self.reply = b"t=error\x1freason=no such server"
        for call in self.every:
            with self.assertRaisesRegex(ValueError, "no such server"):
                call()
        self.reply = OSError(19)
        for call in self.every:
            with self.assertRaises(OSError) as e:
                call()
            self.assertEqual(e.exception.args[0], 19)

    def test_answers(self):
        self.reply = b'{"resourceType":"Bundle","total":"1"}'
        self.assertEqual(self.every[0]()["total"], "1")
        self.reply = b""
        self.assertIsNone(self.fhir.remote_next("ehr"))
        self.reply = b"t=found\x1fmore=1\x1et=patient\x1ffamily=ZEBRANAME"
        patients, more = self.hl7.remote_patients("mpi", family="ZEBRANAME")
        self.assertTrue(more)
        self.assertEqual(patients[0]["family"], "ZEBRANAME")
        self.assertEqual([c[0] for c in self.calls], [9, 9, 10])


if __name__ == "__main__":
    unittest.main()

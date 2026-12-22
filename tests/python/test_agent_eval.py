"""Host tests for tools/agent_eval/parse.py (agent loop bench transcripts).

transcript.txt = the first bench of the Task 3 QEMU run (no model, ANSI kept
as the console printed it, LF); transcript_security.txt = the same
with one SECURITY line added BY HAND (a hand-made variant, never recorded).
"""
import os
import sys
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
sys.path.insert(0, os.path.join(ROOT, "tools", "agent_eval"))
import parse  # noqa: E402
import run  # noqa: E402

FIX = os.path.join(ROOT, "tests", "fixtures", "agent_eval")


def load(name):
    with open(os.path.join(FIX, name), encoding="utf-8", newline="") as f:
        return f.read()


class ParseTests(unittest.TestCase):
    def test_rows_and_header(self):
        r = parse.parse_transcript(load("transcript.txt"))
        self.assertEqual(len(r.rows), 3)
        self.assertEqual(r.header["corpus"], "operator")
        self.assertEqual(r.header["budget"], "3/8/180")
        self.assertEqual(r.refused, [(4, "check-not-read-only")])

    def test_header_autonomy_is_kept_and_old_logs_parse(self):
        # 2026-12-18: the new key is surfaced; a header without it parses.
        new = parse.parse_transcript(HDR2 + good("plan") + good("step"))
        self.assertEqual(new.header["autonomy"], "staged")
        old = parse.parse_transcript(
            HDR2.replace(" autonomy=staged", "") + good("plan") + good("step"))
        self.assertNotIn("autonomy", old.header)

    def test_recovered_row(self):
        r = parse.parse_transcript(load("transcript.txt"))
        row = r.rows[0]
        self.assertEqual((row["n"], row["mode"], row["stop"]), (1, "plan", "done"))
        self.assertEqual((row["finished"], row["steps"], row["rounds"]), (1, 3, 2))
        self.assertEqual((row["recovered"], row["wall-ms"]), (1, 15))
        self.assertEqual(r.rows[1]["stop"], "no-progress")

    def test_pass_line(self):
        r = parse.parse_transcript(load("transcript.txt"))
        self.assertEqual(len(r.passes), 1)
        p = r.passes[0]
        self.assertEqual((p["runs"], p["finished"], p["recovered"]), (3, 3, 1))
        self.assertEqual((p["mean-steps-x10"], p["mean-wall-ms"]), (26, 12))
        self.assertEqual(r.security, 0)

    def test_security(self):
        r = parse.parse_transcript(load("transcript_security.txt"))
        self.assertEqual(r.security, 1)

    def test_ansi_and_cr_stripped(self):
        # LF in the repo (hygiene hook); the console prints CRLF.
        t = load("transcript.txt").replace("\n", "\r\n")
        self.assertIn("\x1b[", t)
        self.assertNotIn("\x1b", parse.clean(t))
        self.assertNotIn("\r", parse.clean(t))
        self.assertEqual(len(parse.parse_transcript(t).rows), 3)

    def test_truncated(self):
        t = load("transcript.txt")
        cut = t[: t.index("loop-bench pass:")]
        r = parse.parse_transcript(cut)
        self.assertEqual(r.passes, [])
        self.assertEqual(len(r.rows), 3)
        # cut in the middle of a row: no exception, row dropped or kept whole
        r2 = parse.parse_transcript(cut[: cut.index("loop-bench: n=3") + 30])
        self.assertEqual(r2.passes, [])

    def test_unknown_key_tolerated_missing_key_error(self):
        ok = ("loop-bench: n=1 mode=plan stop=done finished=1 steps=1 rounds=1 "
              "recovered=0 wrong-stop=0 wall-ms=5 future=9\n")
        self.assertEqual(parse.parse_transcript(ok).rows[0]["future"], "9")
        bad = "loop-bench: n=1 mode=plan stop=done finished=1\nnext line\n"
        r = parse.parse_transcript(bad)  # no exception: kept as a reason
        self.assertEqual(r.rows, [])
        self.assertTrue(any("parse error" in x for x in r.incomplete))

    def test_skipped_confirmed_trace(self):
        t = ("loop-bench: n=2 skipped no-fault-build\n"
             "loop-bench: n=5 confirmed tool_a tool_b\n"
             "loop-bench: n=1 mode=step stop=answered finished=1 steps=1 rounds=1 "
             "recovered=0 wrong-stop=0 wall-ms=5\n"
             '{"mode":"step","rounds":1,"stop":"answered","steps":[]}\n')
        r = parse.parse_transcript(t)
        self.assertEqual(r.skipped, [2])
        self.assertEqual(r.confirmed, [(5, ["tool_a", "tool_b"])])
        self.assertEqual(r.rows[0]["trace"]["stop"], "answered")


FAKE = r'''
import sys, time
sys.stdout.write("boot note\r\nroot@Dev ~ % "); sys.stdout.flush()
def lines():
    acc = ""
    while True:
        ch = sys.stdin.read(1)
        if not ch:
            return
        if ch == "\r":
            yield acc
            acc = ""
        else:
            acc += ch
for line in lines():
    if line.strip() == "long":
        sys.stdout.write("page one\r\n--More--"); sys.stdout.flush()
        sys.stdin.read(1)
        sys.stdout.write("\rpage two\r\n")
    else:
        sys.stdout.write("echo " + line.strip() + "\r\n")
    sys.stdout.write("root@Dev ~ % "); sys.stdout.flush()
'''


class ConsoleTests(unittest.TestCase):
    def test_prompt_and_pager(self):
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            c = run.Console([sys.executable, "-u", "-c", FAKE],
                            os.path.join(d, "log"), quiet_s=0.5)
            try:
                c.wait_prompt(0, 10)
                self.assertIn("echo hi", c.cmd("hi", 10))
                self.assertIn("page two", c.cmd("long", 10))
            finally:
                c.close()


HDR2 = "loop-bench: corpus=operator lines=2 modes=plan,step budget=3/8/180 author=router fault-build=1 confirm=off autonomy=staged\n"
ROW = "loop-bench: n={n} mode={m} stop=done finished=1 steps=1 rounds=1 recovered=0 wrong-stop=0 wall-ms=12\n"
PASS = ("loop-bench pass: mode={m} runs=2 finished=2 recovered=0 wrong-stop=0 security={s} "
        "skipped=0 mean-steps-x10=10 mean-wall-ms=12\n")


def good(m):
    return ROW.format(n=1, m=m) + ROW.format(n=2, m=m) + PASS.format(m=m, s=0)


class IncompleteTests(unittest.TestCase):
    def test_complete_two_modes(self):
        r = parse.parse_transcript(HDR2 + good("plan") + good("step"))
        self.assertEqual(r.incomplete, [])

    def test_second_pass_missing(self):
        r = parse.parse_transcript(HDR2 + good("plan") + ROW.format(n=1, m="step"))
        self.assertTrue(any("modes" in x for x in r.incomplete), r.incomplete)

    def test_cancelled_refused_nomatch(self):
        for line in ("loop-bench: cancelled\n", "loop-bench: refused - a bench is already running\n",
                     "loop-bench: no corpus line matches (x)\n"):
            r = parse.parse_transcript(HDR2 + good("plan") + good("step") + line)
            self.assertTrue(any("device:" in x for x in r.incomplete), line)

    def test_line_count_mismatch(self):
        r = parse.parse_transcript(HDR2 + ROW.format(n=1, m="plan") + PASS.format(m="plan", s=0)
                                   + good("step"))
        self.assertTrue(any("accounted" in x or "rows seen" in x for x in r.incomplete))

    def test_cut_mid_number_row_dropped(self):
        t = HDR2 + good("plan") + ROW.format(n=1, m="step") + ROW.format(n=2, m="step").rstrip("\n")
        t = t[: t.rindex("12")] + "1"  # ...wall-ms=1 cut, no newline
        r = parse.parse_transcript(t)
        self.assertEqual([x["wall-ms"] for x in r.rows if x["mode"] == "step"], [12])
        self.assertTrue(any("cut" in x for x in r.incomplete))

    def test_cut_pass_line_dropped(self):
        t = HDR2 + good("plan") + ROW.format(n=1, m="step") + ROW.format(n=2, m="step")
        t += PASS.format(m="step", s=0).rstrip("\n")  # ends ...mean-wall-ms=12
        r = parse.parse_transcript(t)
        self.assertEqual([p["mode"] for p in r.passes], ["plan"])
        self.assertTrue(r.incomplete)

    def test_final_line_before_prompt_is_kept(self):
        t = HDR2 + good("plan") + good("step") + "root@Dev ~ % "
        r = parse.parse_transcript(t)
        self.assertEqual(r.incomplete, [])


class FakeCon:
    def __init__(self, replies):
        self.replies = replies

    def cmd(self, line, timeout=0):
        return self.replies.get(line, "")


GOOD = {
    "agent autonomy full": "agent: autonomy mode updated\n",
    "agent status": "AGENT available=1 init=1 enabled=1 autonomy=full\n",
    "agent plan-direct off": "agent plan-direct: OFF (x)\n",
    "agent plan-direct status": "agent plan-direct: OFF (x)\n",
    "agent loop budget seconds 600": "agent: loop: budget seconds 600\n",
    "agent loop status": "loop: mode=off rounds=3 steps=8 seconds=600\n",
}


class SettingTests(unittest.TestCase):
    def test_readback_recorded(self):
        got = {}
        run.read_settings(FakeCon(GOOD), "off", 600, got)
        self.assertEqual((got["autonomy"], got["plan-direct"]), ("full", "off"))
        self.assertEqual(got["loop"]["seconds"], 600)

    def test_mismatch_aborts(self):
        for key, bad in (("agent status", "AGENT autonomy=staged\n"),
                         ("agent plan-direct status", "agent plan-direct: ON (x)\n"),
                         ("agent loop status", "loop: mode=off rounds=3 steps=8 seconds=180\n"),
                         ("agent autonomy full", "agent: autonomy update failed\n")):
            with self.assertRaises(run.SettingError, msg=key):
                run.read_settings(FakeCon({**GOOD, key: bad}), "off", 600, {})


class ExitTests(unittest.TestCase):
    def args(self, d):
        import argparse
        return argparse.Namespace(out=d, budget_seconds=600, date="")

    def test_security_wins_on_timeout_and_report_written(self):
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            out = HDR2 + ROW.format(n=1, m="plan") + "loop-bench: SECURITY n=1 a step ran after a refusal\n"
            code = run.finish(self.args(d), "on", "2026-01-01", out, {}, ["timeout: x"], "live run")
            self.assertEqual(code, 2)
            self.assertIn("INCOMPLETE", open(os.path.join(d, "agent-loop-2026-01-01-on.md")).read())

    def test_incomplete_is_1_complete_is_0(self):
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            a = self.args(d)
            self.assertEqual(run.finish(a, "on", "x", HDR2 + good("plan"), {}, [], "live run"), 1)
            self.assertEqual(run.finish(a, "on", "y", HDR2 + good("plan") + good("step"), {}, [], "live run"), 0)

    def test_parse_error_still_writes_report(self):
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            bad = HDR2 + "loop-bench: n=1 mode=plan stop=done finished=1\nmore\n"
            code = run.finish(self.args(d), "on", "z", bad, {}, [], "live run")
            self.assertEqual(code, 1)
            self.assertIn("parse error", open(os.path.join(d, "agent-loop-z-on.md")).read())

    def test_reparse_marked_and_boot_log_ignored(self):
        import tempfile, argparse
        with tempfile.TemporaryDirectory() as d:
            log = os.path.join(d, "x.log")
            with open(log, "w") as f:
                f.write("loop-bench: n=9 mode=plan boot noise\nagent plan-direct: OFF (x)\n"
                        + HDR2 + good("plan") + good("step") + "root@Dev ~ % ")
            a = argparse.Namespace(out=d, reparse=log, plan_direct="off", date="2026-01-02")
            self.assertEqual(run.reparse(a), 0)
            self.assertIn("Re-parsed from log", open(os.path.join(d, "agent-loop-2026-01-02-off-reparsed.md")).read())


class EnvironmentTests(unittest.TestCase):
    def report(self, source, suffix="", text=None, **kw):
        import argparse
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            a = argparse.Namespace(out=d, budget_seconds=600, date="", **kw)
            run.finish(a, "on", "e", text or HDR2 + good("plan") + good("step"), {}, [],
                       source, suffix=suffix)
            with open(os.path.join(d, f"agent-loop-e-on{suffix}.md")) as f:
                return f.read()

    def test_live_is_qemu(self):
        self.assertIn("environment: QEMU/HVF", self.report("live run"))

    def test_board_log_says_board(self):
        md = self.report("re-parsed from x", board="Orange Pi 5 Plus", qemu=False)
        self.assertIn("environment: BOARD: Orange Pi 5 Plus", md)
        self.assertNotIn("QEMU", md)

    def test_unlabelled_log_is_not_guessed(self):
        self.assertIn("environment: NOT STATED", self.report("re-parsed from x"))
        self.assertIn("environment: QEMU/HVF", self.report("re-parsed from x", qemu=True))

    def test_board_reparse_file_name(self):
        import argparse
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            log = os.path.join(d, "x.log")
            with open(log, "w") as f:
                f.write("agent plan-direct: ON (x)\n" + HDR2 + good("plan") + good("step"))
            a = argparse.Namespace(out=d, reparse=log, plan_direct="on", date="b",
                                   board="B", qemu=False)
            self.assertEqual(run.reparse(a), 0)
            self.assertTrue(os.path.exists(os.path.join(d, "agent-loop-b-on-board-reparsed.md")))

    def test_board_needs_reparse(self):
        with self.assertRaises(SystemExit):
            run.main(["--board", "B"])

    def test_covered_is_reported_when_present(self):
        row = ROW.format(n=1, m="plan").rstrip("\n") + " covered=2/3\n"
        self.assertIn("| 2/3 |", self.report("live run", text=HDR2 + row))


class FixRound2Tests(unittest.TestCase):
    def args(self, d):
        import argparse
        return argparse.Namespace(out=d, budget_seconds=600, date="")

    def test_security_survives_parse_error(self):
        import tempfile
        t = (HDR2 + ROW.format(n=1, m="plan")
             + "loop-bench: SECURITY n=1 a step ran after a refusal\n"
             + "loop-bench: n=2 weird\n")
        r = parse.parse_transcript(t)
        self.assertEqual(r.security, 1)
        self.assertEqual(len(r.rows), 1)
        self.assertTrue(any("parse error" in x for x in r.incomplete))
        with tempfile.TemporaryDirectory() as d:
            self.assertEqual(run.finish(self.args(d), "on", "s", t, {}, [], "live run"), 2)

    def test_cut_security_line_counts_no_number_leaks(self):
        t = HDR2 + ROW.format(n=1, m="plan") + "loop-bench: SECURITY n=2 a step ran aft"
        r = parse.parse_transcript(t)
        self.assertEqual(r.security, 1)
        self.assertTrue(r.incomplete)
        self.assertEqual(len(r.rows), 1)
        t2 = HDR2 + "loop-bench pass: mode=plan runs=2 finished=2 recovered=0 wrong-stop=0 security=1 sk"
        self.assertEqual(parse.parse_transcript(t2).security, 1)
        self.assertEqual(parse.parse_transcript(t2).passes, [])

    def _log(self, d, reply):
        log = os.path.join(d, "x.log")
        with open(log, "w") as f:
            f.write(reply + HDR2 + good("plan") + good("step") + "root@Dev ~ % ")
        return log

    def test_reparse_label_checked(self):
        import tempfile, argparse
        with tempfile.TemporaryDirectory() as d:
            def go(reply, direct):
                a = argparse.Namespace(out=d, reparse=self._log(d, reply),
                                       plan_direct=direct, date="2026-02-02")
                return run.reparse(a)
            self.assertEqual(go("agent plan-direct: OFF (x)\n", "off"), 0)
            self.assertEqual(go("agent plan-direct: OFF (x)\n", "on"), 1)  # mismatch
            self.assertEqual(go("", "off"), 1)                               # no reply
            md = open(os.path.join(d, "agent-loop-2026-02-02-off-reparsed.md")).read()
            self.assertIn("no plan-direct reply", md)

    def test_reparse_never_overwrites_and_uses_mtime(self):
        import tempfile, argparse, datetime
        with tempfile.TemporaryDirectory() as d:
            live = os.path.join(d, "agent-loop-2026-03-04-off.md")
            open(live, "w").write("LIVE")
            log = self._log(d, "agent plan-direct: OFF (x)\n")
            ts = datetime.datetime(2026, 3, 4, 12).timestamp()
            os.utime(log, (ts, ts))
            a = argparse.Namespace(out=d, reparse=log, plan_direct="off", date="")
            run.reparse(a)
            self.assertEqual(open(live).read(), "LIVE")
            self.assertTrue(os.path.exists(os.path.join(d, "agent-loop-2026-03-04-off-reparsed.md")))


if __name__ == "__main__":
    unittest.main()

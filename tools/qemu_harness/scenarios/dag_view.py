"""test-dag-view: the plan-run checklist and `dag output`.

Board 2026-11-02: a "check cpu" plan turn printed raw plan JSON, seven full
command dumps and step ids such as `sk1s3`. The renderer is the pure
console_view leaf (host tests cover its rules); this scenario covers the CLI
wiring through `dag run --brief`, which shares the plan turn's executor and
needs no model: rows named by command, the htop preview, a failed step printed
whole, a skipped dependent, and the capture `dag output` gives back; then
"check cpu" end to end through the direct route. The plain `dag run` format
stays what it was.
"""
import re

from harness import BANNER, QemuConsole, qemu_virt_argv

MANIFEST = (
    '{"name":"view","steps":['
    '{"id":"sk1s1","cmd":"htop"},'
    '{"id":"bad","cmd":"storage status","expect":"zzz-not-printed","needs":["sk1s1"]},'
    '{"id":"later","cmd":"storage status","needs":["bad"]}]}'
)


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        con.assert_transcript(BANNER, "missing CLI banner")
        con.run("agent enable", timeout=60)
        con.run(f"write /var/view.json {MANIFEST}", timeout=60)

        brief = con.run("dag run --brief /var/view.json", timeout=120)
        for pattern, message in [
            (r"✓.*\[1/3\] htop", "ok row not named by its command"),
            (r"CPU\[\|*\s*\] +\d+%", "htop preview missing"),
            (r"CPU split: ", "CPU split not in the htop preview"),
            (r"… \d+ more lines: dag output 1", "more-lines hint missing"),
            (r"✗.*\[2/3\] storage status.*failed", "failed row missing"),
            (r"storage: ", "failed step output not printed"),
            (r"\[3/3\] storage status.*skipped", "skipped row missing"),
            (r"done.*: 1 ok, 1 failed, 1 skipped", "summary line missing"),
        ]:
            assert re.search(pattern, brief), f"{message}\n{brief}"
        for pattern, message in [
            (r"htop svc core", "machine tail leaked into the preview"),
            (r"sk1s1", "generated step id leaked into the checklist"),
            (r"dag: \[", "plain dag lines in the checklist"),
        ]:
            assert not re.search(pattern, brief), f"{message}\n{brief}"

        # `dag output` is paged at 22 rows; the harness reads it whole.
        con.run("llm paging off", timeout=60)
        full = con.run("dag output 1", timeout=60)
        assert "dag: [1/3] htop -> ok" in full, full
        assert "htop svc core" in full, f"capture not returned whole\n{full}"
        by_id = con.run("dag output bad", timeout=60)
        assert "dag: [2/3] storage status -> failed" in by_id, by_id
        missing = con.run("dag output 9", timeout=60)
        assert "no step '9' in the last run" in missing, missing

        # Board 2026-11-02: "check cpu" was a 7-step plan. It names one tool
        # completely, so it runs that tool with no planner — which also means
        # it works here, where QEMU has no model loaded.
        cpu = con.run("check cpu", timeout=120)
        for pattern, message in [
            (r"plan htop_snapshot · 1 step", "direct-route header missing"),
            (r"✓.*\[1/1\] htop", "htop row missing"),
            (r"CPU\[\|*\s*\] +\d+%", "htop preview missing"),
            (r"done.*: 1 ok", "summary line missing"),
        ]:
            assert re.search(pattern, cpu), f"{message}\n{cpu}"
        for pattern, message in [
            (r"no-planner|plan prompt|summary", "planner or summary ran for a direct route"),
        ]:
            assert not re.search(pattern, cpu), f"{message}\n{cpu}"

        plain = con.run("dag run /var/view.json", timeout=120)
        assert "dag: [1/3] sk1s1 ... ok" in plain, plain
        assert "dag: done ok=1 failed=1 skipped=1" in plain, plain

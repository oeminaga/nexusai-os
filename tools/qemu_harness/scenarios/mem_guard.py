"""test-mem-guard: the agent's background watch on memory (2026-12-31).

`kernel/mem_guard.rs` is the rule, `agent_control::act_on_memory_shortage`
runs it once a second in the agent's ticks.  Under test, on a
`page-pool-resize` + `fault-injection` build whose heap is made short with
`fault inject heap-hold`:

  * a healthy device: nothing is done;
  * advisory autonomy, idle console: the agent says what would help, once,
    and changes nothing;
  * staged autonomy, while a Python script runs: the agent hands the page
    pool's untouched part to the heap by itself, once, audited;
  * the shortage ends: the watch says ok again, and Python still allocates.

Not tested here: unloading the planner or coder model (this guest has no
model; the order and the in-use rule are host tests), a board, and a heap
that is short because of real buffers.
"""
import re
import time

from harness import BANNER, QemuConsole, qemu_virt_argv

STATUS = re.compile(r"mem: pages (\d+) MiB, (\d+) in use; heap (\d+) MiB; (.*)")
GUARD = re.compile(r"mem: guard (ok|SHORT) shortages=(\d+) steps=(\d+) last=(\S+)")
ADVICE = "advisory autonomy: 'mem pages <MiB>' would give the heap more"
DONE = "agent: memory was short: page pool made smaller"


def pages(con):
    m = STATUS.search(con.run("mem pages", timeout=60))
    assert m, "no page pool status"
    return int(m.group(1)), int(m.group(3)), m.group(4)


def guard(con):
    out = con.run("mem guard", timeout=60)
    m = GUARD.search(out)
    assert m, f"no guard status in: {out!r}"
    return m.group(1), int(m.group(2)), int(m.group(3)), m.group(4)


def run(kernel, log, cpu_args):
    # 4 GiB: the heap-hold verb touches the whole heap, which the default
    # 512 MiB guest does not back.
    argv = qemu_virt_argv(
        kernel, cpu_args=cpu_args, mem="4G", extra=["-device", "virtio-gpu-pci"]
    )
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        out = con.run("python -c print('BEFORE', 6 * 7)", timeout=120)
        assert "BEFORE 42" in out, out
        total, heap, rest = pages(con)
        m = re.search(r"can shrink to (\d+) MiB", rest)
        assert m, rest
        smallest = int(m.group(1))

        # Healthy: the watch sees nothing, whatever the autonomy.
        con.run("agent autonomy staged", timeout=60)
        time.sleep(15)
        assert guard(con) == ("ok", 0, 0, "none")
        out = con.run("agent command mem guard", timeout=60)
        assert GUARD.search(out), f"the agent cannot read the watch: {out!r}"

        # Advisory, idle console: said once, nothing changed.
        con.run("agent autonomy advisory", timeout=60)
        out = con.run("fault inject heap-hold 4096", timeout=120)
        assert "fault: heap-hold largest_free=" in out, out
        time.sleep(20)
        state = guard(con)
        assert state == ("SHORT", 1, 0, "pages-to-heap"), state
        time.sleep(5)
        assert pages(con)[0] == total, "advisory agent resized the pool"
        con.assert_transcript(re.escape(ADVICE), "no advice under advisory autonomy")
        assert con.transcript().count(ADVICE) == 1, "advice repeated"

        # The shortage ends; a new one starts under staged autonomy and is
        # met while a script runs (the hold time has passed inside it).
        con.run("fault inject heap-release", timeout=60)
        time.sleep(3)
        assert guard(con)[0] == "ok"
        con.run("agent autonomy staged", timeout=60)
        con.run("fault inject heap-hold 4096", timeout=120)
        out = con.run(
            "python -c import time; time.sleep(25); print('SCRIPT', 'DONE')", timeout=180
        )
        assert "SCRIPT DONE" in out, out
        assert DONE in out, f"the agent did not act while the script ran: {out!r}"
        assert out.index(DONE) < out.index("SCRIPT DONE"), out
        total2, heap2, _ = pages(con)
        assert total2 == smallest, (total2, smallest)
        assert heap2 == heap + (total - smallest), (heap, heap2)
        state = guard(con)
        assert state[1:] == (2, 1, "pages-to-heap") or state[3] == "nothing-left", state
        assert state[2] == 1, state

        con.run("fault inject heap-release", timeout=60)
        time.sleep(3)
        assert guard(con)[0] == "ok"
        assert guard(con)[2] == 1, "a second step without a shortage"
        out = con.run(
            "python -c b=bytearray(4*1024*1024); b[-1]=7; print('AFTER', b[-1], len(b))",
            timeout=120,
        )
        assert "AFTER 7 4194304" in out, out
        out = con.run("mem", timeout=60)
        assert "bad frees" not in out, out
        con.run("audit verify", timeout=120)
    con.assert_transcript(BANNER, "missing CLI banner")
    con.assert_not_transcript(r"OOM!|panic|Data abort|translation fault", "memory fault")

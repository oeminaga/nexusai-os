"""test-page-pool: `mem pages` on a `page-pool-resize` build (2026-12-31).

The page pool fills from the top, so its untouched part lies next to the heap
and `mem pages <MiB>` hands it over.  Under test: the size and the smallest
size are reported, sizes the rule refuses are refused and change nothing, a
resize moves exactly that much to the heap, and Python (whose heap is page
frames) still allocates afterwards.

Not tested here: a kernel buffer placed in the heap's new room (the QEMU heap
is never full enough to reach it; the allocator's side is a host test), and
what the boundary does to a board with a camera or a second screen open.

QEMU virt only: what the boundary does to a board with a camera or a second
screen open is not tested here.
"""
import re

from harness import BANNER, QemuConsole, qemu_virt_argv

STATUS = re.compile(r"mem: pages (\d+) MiB, (\d+) in use; heap (\d+) MiB; can shrink to (\d+) MiB")


def status(con):
    out = con.run("mem pages", timeout=60)
    m = STATUS.search(out)
    assert m, f"no page pool status with a smallest size in: {out!r}"
    return tuple(int(g) for g in m.groups())


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        # Python first: its heap is page frames, taken before the resize.
        out = con.run("python -c print('BEFORE', 6 * 7)", timeout=120)
        assert "BEFORE 42" in out, out
        total, used, heap, smallest = status(con)
        assert 256 <= smallest < total, (total, smallest)

        for arg, why in [
            ("100", "under the minimum"),
            (str(total), "that size already"),
            (str(total + 64), "only at the next start"),
            ("abc", "usage mem pages"),
        ]:
            out = con.run(f"mem pages {arg}", timeout=60)
            assert why in out, f"mem pages {arg}: {out!r}"
        assert status(con) == (total, used, heap, smallest), "a refused size changed the pool"

        # The agent: refused under advisory autonomy, allowed under staged.
        # It takes half of what can go; the operator takes the rest below.
        con.run("agent autonomy advisory", timeout=60)
        mid = (total + smallest) // 2
        out = con.run(f"agent command mem pages {mid}", timeout=60)
        assert re.search(r"requires agent autonomy (staged|full)", out), out
        assert "moved from the page pool" not in out, out
        out = con.run("agent command mem pages", timeout=60)
        assert STATUS.search(out), f"the agent cannot read the pool size: {out!r}"
        assert status(con) == (total, used, heap, smallest), "advisory agent resized the pool"
        con.run("agent autonomy staged", timeout=60)
        out = con.run(f"agent command mem pages {mid}", timeout=60)
        assert f"mem: {total - mid} MiB moved from the page pool to the heap" in out, out
        heap += total - mid
        total = mid

        out = con.run(f"mem pages {smallest}", timeout=60)
        moved = total - smallest
        assert f"mem: {moved} MiB moved from the page pool to the heap" in out, out
        total2, used2, heap2, _ = status_or_fixed(con)
        assert total2 == smallest, (total2, smallest)
        assert heap2 == heap + moved, (heap, heap2, moved)
        assert used2 == used, (used, used2)

        # Python still allocates from the smaller pool.
        out = con.run(
            "python -c b=bytearray(4*1024*1024); b[-1]=7; print('AFTER', b[-1], len(b))",
            timeout=120,
        )
        assert "AFTER 7 4194304" in out, out
        out = con.run("mem", timeout=60)
        assert re.search(rf"heap  \[.*\] main \d+/{heap2} MiB", out), out
        assert "bad frees" not in out, out
        out = con.run("mem advise", timeout=60)
        assert "mem: advise" in out, out
        out = con.run("audit verify", timeout=120)
    con.assert_transcript(BANNER, "missing CLI banner")
    con.assert_not_transcript(r"OOM!|panic|Data abort|translation fault", "memory fault after the resize")


def status_or_fixed(con):
    out = con.run("mem pages", timeout=60)
    m = re.search(r"mem: pages (\d+) MiB, (\d+) in use; heap (\d+) MiB; (.*)", out)
    assert m, out
    return int(m.group(1)), int(m.group(2)), int(m.group(3)), m.group(4)

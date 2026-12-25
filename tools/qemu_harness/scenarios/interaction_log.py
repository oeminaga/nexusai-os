"""test-interaction-log: the interaction log end to end (UCF LOG-007).

One metadata row per exchange with a language model or the outside world in
/var/log/interaction.log, never content.  Two boots on one disk:

Boot 1
  * an inbound SSH connection from the host (a raw TCP client that reads the
    banner and leaves) is one `open` row and one `close` row with byte
    totals on `chan=ssh`,
  * the DHCP exchange is a `chan=dhcp` flow (UDP),
  * a local inference request with no model loaded is a `chan=llm-local`
    row with `outcome=fail` — and the marker word in its prompt is in NO row,
  * a console command is a `chan=console` row that names the command word
    (never an argument) and carries a request number,
  * a `dag run` is a start row, one row per step with the command word and
    an end row with the counts, all under the request number of the line
    that started it (`log io req=<n>` reads the turn back),
  * setting changes and clock events are mirrored by class (`chan=config`,
    `chan=system`),
  * `log io` filters, `log io stats`, `log io verify` and `audit verify`.

Boot 2
  * the line chain continues from boot 1 (`seq` keeps counting, verify OK)
    and rows carry `boot=2`,
  * a line appended to the file by hand is found by `log io verify`.
"""
import pathlib
import re
import socket
import time

from harness import QemuConsole, free_tcp_port, qemu_virt_argv

REPO = pathlib.Path(__file__).resolve().parents[3]
MARKER = "ZEBRAQUARTZ"
ROW = r"io seq=\d+ utc=\S+ tq=\S+ up=\d+ "
MANIFEST = (
    '{"name":"iolog","steps":['
    '{"id":"a","cmd":"htop"},'
    '{"id":"b","cmd":"storage status","expect":"zzz-not-printed","needs":["a"]},'
    '{"id":"c","cmd":"storage status","needs":["b"]}]}'
)


def poke_ssh(port: int) -> int:
    """Connect to the forwarded SSH port, read the server banner, leave."""
    deadline = time.monotonic() + 60
    while True:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=10) as s:
                s.settimeout(10)
                s.sendall(b"SSH-2.0-nexusai-interaction-log-test\r\n")
                got = s.recv(256)
                if got:
                    return len(got)
        except OSError:
            pass
        if time.monotonic() > deadline:
            raise AssertionError("no SSH banner from the guest")
        time.sleep(1)


def rows(text: str) -> list[str]:
    return [l.strip() for l in text.splitlines() if re.match(ROW, l.strip())]


def seqs(text: str) -> list[int]:
    return [int(m.group(1)) for m in re.finditer(r"^io seq=(\d+) ", text, re.M)]


def run(kernel, log, cpu_args):
    state = REPO / ".state"
    state.mkdir(exist_ok=True)
    disk = state / "interaction-log-test.img"
    with disk.open("wb") as fh:  # blank volume, truncated on every run
        fh.truncate(128 * 1024 * 1024)
    port = free_tcp_port()
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        "-device", "virtio-net-pci,netdev=net0",
        "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{port}-:22",
    ])

    # ── Boot 1 ──────────────────────────────────────────────────────────
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        con.run("sshd start", expect=r"sshd: (started|already running)", timeout=120)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)
        poke_ssh(port)
        con.run(f"llm infer 8 {MARKER} what is this", timeout=180)
        # The sweep closes an ended TCP flow within a second or two.
        deadline = time.monotonic() + 60
        while True:
            ssh = con.run("log io 20 chan=ssh", timeout=60)
            if "note=close" in ssh:
                break
            assert time.monotonic() < deadline, "ssh flow never closed in the log"
            time.sleep(2)
        opened = [l for l in rows(ssh) if "note=open" in l]
        closed = [l for l in rows(ssh) if "note=close" in l]
        assert opened and "dir=in" in opened[-1] and "what=tcp/22" in opened[-1], ssh
        assert re.search(r"peer=\d+\.\d+\.\d+\.\d+:\d+ ", opened[-1]), ssh
        m = re.search(r" rx=(\d+) tx=(\d+) ", closed[-1])
        assert m and int(m.group(1)) > 0 and int(m.group(2)) > 0, f"no byte totals: {closed[-1]}"

        llm = con.run("log io chan=llm-local", timeout=60)
        assert re.search(r"dir=local chan=llm-local .*outcome=fail", llm), llm

        dhcp = con.run("log io chan=dhcp", timeout=60)
        assert re.search(r"chan=dhcp .*what=udp/68 note=open", dhcp), dhcp

        console = con.run("log io 5 chan=console", timeout=60)
        assert re.search(
            r"dir=in chan=console .*what=log note=command .* v=2 boot=1 req=[1-9]\d* org=operator ",
            console), console
        # The inference line is a console row with its verb; its text is not.
        assert re.search(r"chan=console .*what=llm note=command",
                         con.run("log io 50 chan=console what=llm", timeout=60))

        # A run of steps: start, one row per step, end — one request number.
        con.run("agent enable", timeout=60)
        con.run(f"write /var/iolog.json {MANIFEST}", timeout=60)
        con.run("dag run /var/iolog.json", timeout=120)
        agent = con.run("log io 40 chan=agent what=dag-run", timeout=60)
        start = [l for l in rows(agent) if "what=dag-run note=start" in l]
        assert start and " tin=3 " in start[-1], agent
        req = re.search(r" req=(\d+) ", start[-1]).group(1)
        assert req != "0", start[-1]
        turn = con.run(f"log io 40 req={req}", timeout=60)
        for pattern, message in [
            (r"chan=console .*what=dag note=command .*org=operator", "the operator's own line"),
            (r"chan=agent .*what=dag-run:htop note=step .*outcome=ok", "step 1 by its command word"),
            (r"chan=agent .*what=dag-run:storage note=step .*outcome=fail", "failed step"),
            (r"chan=agent .*what=dag-run note=ok1/fail1/skip1 .*outcome=fail", "summary row"),
        ]:
            assert re.search(pattern, turn), f"{message} missing from the turn:\n{turn}"
        for line in rows(turn):
            assert f" req={req} " in line, line
            assert "status" not in line, f"a step argument reached the log: {line}"

        # The agent journal's verdict on the run, and no second row for the
        # journal's own bookkeeping.
        assert re.search(r"chan=agent .*what=dag-run note=journal .*outcome=fail", turn), turn
        assert "what=agent-control" not in turn, turn
        # Setting changes and clock events are mirrored by class, with the
        # boot number even though they were queued before the file was read.
        early = con.run("log io 200 org=kernel", timeout=60)
        assert re.search(r"chan=system .*what=wall_clock note=audit .* boot=1 ", early), early
        assert re.search(r"chan=config .*note=audit .* boot=1 ", early), early
        assert " boot=0 " not in early, early

        assert "no matching rows" in con.run("log io chan=nosuch", timeout=60)
        assert "not a filter" in con.run("log io bogus", timeout=60)
        stats = con.run("log io stats", timeout=60)
        assert re.search(
            r"log: io emitted=\d+ persisted=\d+ queued=\d+ dropped=0 contended=0 append-failures=0"
            r".* boot=1 req=[1-9]\d*",
            stats), stats
        assert re.search(
            r"log: io stores file=ok repairs=0 outages=0 held-bytes=0 backup=not-built collector=not-built",
            stats), stats

        everything = con.run("log io 200", timeout=120)
        assert len(rows(everything)) >= 8, everything
        # The prompt went to the model path; no row may carry a word of it.
        for line in rows(everything) + rows(llm):
            assert MARKER not in line, f"prompt text in the log: {line}"
        verify = con.run("log io verify", timeout=120)
        assert re.search(r"interaction\.log lines=\d+ chain OK", verify), verify
        con.run("audit verify", expect=r"audit: persisted chain OK", timeout=120)
        boot1_last = max(seqs(everything))

    # ── Boot 2 ──────────────────────────────────────────────────────────
    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        everything = con.run("log io 200", timeout=120)
        got = seqs(everything)
        assert got and max(got) > boot1_last, f"seq did not continue past {boot1_last}: {got[-5:]}"
        assert got == sorted(got) and len(set(got)) == len(got), "seq not strictly increasing"
        assert re.search(r" boot=2 ", con.run("log io 5 boot=2", timeout=60)), "no boot=2 rows"
        assert " boot=2 req=" in con.run("log io stats", timeout=60)
        verify = con.run("log io verify", timeout=120)
        assert re.search(r"interaction\.log lines=\d+ chain OK", verify), verify
        con.run("append /var/log/interaction.log tampered", timeout=60)
        verify = con.run("log io verify", timeout=120)
        assert re.search(r"interaction\.log lines=\d+ chain MISMATCH at line \d+", verify), verify

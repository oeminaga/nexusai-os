"""test-interaction-backup: the interaction log's backup region (UCF LOG-007).

A second copy of every row in a raw 8 MiB ring outside the filesystem
(feature `io-log-backup`).  The disk carries a filesystem confined below the
region; the kernel is built with the region's first LBA.  Three boots:

Boot A - the region is NOT marked
  * `log io stats` says `backup=not-reserved`,
  * and the host finds the region untouched: the kernel writes only where a
    marker says it may.

Boot 1 - the host has written the marker
  * `backup=ok`, `log io verify` checks the backup rows' chain,
  * the host reads the ring straight off the disk image with its own reader
    and finds the rows,
  * writes to the log file are made to fail (test-only `fault inject`): the
    console says so once, the rows are held, printed on the console and
    still reach the backup; when writes work again the held rows land,
  * writes fail again and stay failed until the power goes.

  * level 3 (vendor defaults baked: level 3, retention 30 days, key from
    `tools/iolog_tool.py keygen`): text records go to the COLLECTOR region,
    sealed; none reaches the log file; the host opens them with the private
    key and finds the operator's command line,
  * `log io config` shows and changes the settings; an agent-origin change
    is refused,
  * file AND raw regions fail (test-only): the state is FLAGGED, commands
    still answer, the flag clears when a store is back.

Boot 2
  * the rows the file never got are restored from the raw regions,
  * the chain continues (`seq`, verify OK) and rows carry the new boot
    number; the retention setting survived.
"""
import pathlib
import re
import struct
import subprocess
import sys
import zlib

from harness import QemuConsole, qemu_virt_argv
from user_helpers import secret_from

REPO = pathlib.Path(__file__).resolve().parents[3]
SECTOR = 512
REGION_SECTORS = 16_384
BACKUP_LBA = 245_760  # keep in sync with the Makefile target
ADMIN_PW = "Iolog-Admin-Pw-2026"
SLOW = 180
COLLECTOR_LBA = 262_144
COLLECTOR_SECTORS = 32_768
KEY_DIR = REPO / ".state" / "iolog-test-key"
TOOL = REPO / "tools" / "iolog_tool.py"
HEADER = 26


def marker(sectors: int) -> bytes:
    return (b"NXIOBKR1" + struct.pack("<IQ", 2, sectors)).ljust(SECTOR, b"\0")


MARKER = marker(REGION_SECTORS)


def region(disk: pathlib.Path) -> bytes:
    with disk.open("rb") as fh:
        fh.seek(BACKUP_LBA * SECTOR)
        return fh.read(REGION_SECTORS * SECTOR)


def ring_lines(disk: pathlib.Path) -> list[str]:
    """Independent reader of the ring (shares no code with the kernel)."""
    data = region(disk)[2 * SECTOR:]
    n = REGION_SECTORS - 2
    found = {}
    for i in range(n):
        s = data[i * SECTOR:(i + 1) * SECTOR]
        if s[:4] != b"IOB2":
            continue
        seq, used = struct.unpack_from("<QH", s, 4)
        (crc,) = struct.unpack_from("<I", s, 14)
        if seq == 0 or used > SECTOR - HEADER or seq % n != i:
            continue
        if zlib.crc32(s[:14] + s[18:]) != crc:
            continue
        found[seq] = s[HEADER:HEADER + used]
    if not found:
        return []
    newest = max(found)
    # A short sector that is not the newest ends where a failed rewrite left
    # it: mark the break so no line is glued across it.
    stream = b"".join(found[q] + (b"\n\x00" if len(found[q]) < SECTOR - HEADER and q != newest else b"")
                      for q in sorted(found))
    return [l for l in stream.decode("ascii", "replace").split("\n") if l.startswith("io seq=")]


def collector(disk: pathlib.Path) -> bytes:
    with disk.open("rb") as fh:
        fh.seek(COLLECTOR_LBA * SECTOR)
        return fh.read(COLLECTOR_SECTORS * SECTOR)


def tool(*args: str) -> str:
    return subprocess.run([sys.executable, str(TOOL), *args], check=True,
                          capture_output=True, text=True).stdout


def seqs(text: str) -> list[int]:
    return [int(m.group(1)) for m in re.finditer(r"^io seq=(\d+) ", text, re.M)]


def run(kernel, log, cpu_args):
    disk = REPO / ".state" / "interaction-backup-test.img"
    assert disk.exists(), "the Makefile target stages the disk"
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    assert region(disk) == bytes(REGION_SECTORS * SECTOR), "region not blank before the first boot"

    # ── Boot A: no marker ───────────────────────────────────────────────
    with QemuConsole(argv, log + ".bootA") as con:
        con.boot(timeout=300)
        stats = con.run("log io stats", timeout=60)
        assert "backup=not-reserved collector=not-reserved" in stats, stats
        assert "text=off(no-raw-region)" in stats, stats
        assert "backup region absent" in con.run("log io verify", timeout=120)
    assert region(disk) == bytes(REGION_SECTORS * SECTOR), \
        "the kernel wrote to a region nobody reserved"
    assert collector(disk) == bytes(COLLECTOR_SECTORS * SECTOR), \
        "the kernel wrote to a collector region nobody marked"

    with disk.open("r+b") as fh:
        fh.seek(BACKUP_LBA * SECTOR)
        fh.write(MARKER)
    tool("mark", str(disk), str(COLLECTOR_LBA), str(COLLECTOR_SECTORS),
         "--pub", str(KEY_DIR / "iolog-seal.pub"))

    # ── Boot 1: marked ──────────────────────────────────────────────────
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        con.run("net status", timeout=60)
        con.run("echo marker-text-7731", timeout=60)
        stats = con.run("log io stats", timeout=60)
        assert re.search(r"stores file=ok repairs=0 outages=0 held-bytes=0 backup=ok collector=ok", stats), stats
        assert re.search(r"flag=clear times=0 text=on text-records=[1-9]", stats), stats
        assert re.search(r"collector region sectors=32766 ", stats), stats
        cfg = con.run("log io config", timeout=60)
        assert "level=3 channels=all retention_days=30 text=on" in cfg, cfg
        # A change needs an Admin sign-in; an agent line is refused outright.
        assert "sign-in required" in con.run("log io config retention 45", timeout=60)
        admin = secret_from(con.run(f"user add admin1 admin {ADMIN_PW}", timeout=SLOW))
        assert "user: admin1 active" in con.run(
            f"user confirm admin1 {ADMIN_PW} {admin.fresh()}", timeout=SLOW)
        assert "retention_days=45" in con.run(
            f"log io config retention 45 --by admin1 {ADMIN_PW} {admin.fresh()}", timeout=SLOW)
        refused = con.run(f"fault as-agent log io config level 1 --by admin1 {ADMIN_PW} 000000",
                          timeout=60)
        assert "refused for the agent" in refused, refused
        assert "level=3" in con.run("log io config", timeout=60)
        verify = con.run("log io verify", timeout=120)
        assert re.search(r"interaction\.log lines=\d+ chain OK", verify), verify
        m = re.search(r"backup region lines=(\d+) device-breaks=0 chain OK", verify)
        assert m and int(m.group(1)) >= 3, verify

        # File writes fail: the rows are held, shown and still copied to
        # the backup.
        con.run("fault inject io-log-file-fail", timeout=60)
        con.run("storage status", timeout=60)
        con.run("log io 1", timeout=60)  # a read drains the queue: one write attempt
        after = con.run("log io stats", timeout=60)
        con.wait_transcript(r"interaction log: cannot write the log file", timeout=60)
        assert re.search(r"stores file=FAILING repairs=\d+ outages=1 held-bytes=[1-9]\d* backup=ok", after), after
        assert re.search(r"^io seq=\d+ .*chan=console .*what=storage note=command",
                         con.transcript(), re.M), "held rows were not printed on the console"
        # Writes work again: the held rows land, in order, chain intact.
        con.run("fault inject io-log-file-ok", timeout=60)
        con.run("log io 1", timeout=60)
        back = con.run("log io stats", timeout=60)
        con.wait_transcript(r"interaction log: log file is writable again", timeout=60)
        assert re.search(r"stores file=ok repairs=\d+ outages=1 held-bytes=0 backup=ok", back), back
        verify = con.run("log io verify", timeout=120)
        assert re.search(r"interaction\.log lines=\d+ chain OK", verify), verify
        assert re.search(r"backup region lines=\d+ device-breaks=0 chain OK", verify), verify
        assert re.search(r"what=storage note=command", con.run("log io 30 chan=console", timeout=60))
        # No store works: flagged, the console still answers, cleared after.
        con.run("fault inject io-log-file-fail", timeout=60)
        con.run("fault inject io-log-store-fail", timeout=60)
        con.run("log io 1", timeout=60)
        con.wait_transcript(r"interaction log: FLAGGED: no store takes rows", timeout=60)
        assert "flag=RAISED times=1" in con.run("log io stats", timeout=60)
        assert re.search(r"net\b", con.run("net status", timeout=60)), "a command stopped answering"
        con.run("fault inject io-log-store-ok", timeout=60)
        con.run("fault inject io-log-file-ok", timeout=60)
        con.run("log io 1", timeout=60)
        con.wait_transcript(r"interaction log: a store takes rows again; flag cleared", timeout=60)
        assert "flag=clear times=1" in con.run("log io stats", timeout=60)
        assert "note=store-flag-cleared" in con.run("log io 40 chan=log", timeout=60)
        # Text never reaches the log file.
        whole = con.run("log io 400", timeout=120)
        assert "marker-text-7731" not in whole and "\ntx " not in whole, "text in the log file"
        # And fail for good: these rows exist only in the raw regions.
        con.run("fault inject io-log-file-fail", timeout=60)
        con.run("htop", timeout=60)
        con.run("log io 1", timeout=60)
        boot1_last = max(seqs(con.transcript()))

    on_disk = ring_lines(disk)
    assert len(on_disk) >= 6, on_disk
    assert any("chan=console" in l and "what=net note=command" in l for l in on_disk), on_disk
    assert any("what=htop note=command" in l for l in on_disk), "a row written during the outage is missing"
    assert max(seqs("\n".join(on_disk))) >= boot1_last, "newest row did not reach the backup"

    # The vendor reads the collector with the private key.
    opened = tool("read", str(disk), str(COLLECTOR_LBA), "--key", str(KEY_DIR / "iolog-seal.pem"))
    assert re.search(r"text boot=\d+ req=\d+ ch=console k=command id=\d+ len=\d+: 'echo marker-text-7731'",
                     opened), opened[-2000:]
    assert "marker-text-7731" not in collector(disk).decode("latin-1"), "text stored in the clear"
    assert "marker-text-7731" not in region(disk).decode("latin-1"), "text stored in the clear"
    assert re.search(r"^io seq=\d+ .*what=echo note=command", tool("rows", str(disk), str(COLLECTOR_LBA)), re.M)

    # ── Boot 2: the file is refilled from the raw regions ───────────────
    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        con.assert_transcript(r"interaction log: \d+ row\(s\) restored from the raw regions",
                              "no restore from the backup region")
        everything = con.run("log io 200", timeout=120)
        got = seqs(everything)
        assert got == sorted(got) and len(set(got)) == len(got), got
        assert boot1_last in got and max(got) > boot1_last, (boot1_last, got[-5:])
        assert re.search(r"what=htop note=command .* boot=2 ", everything), everything
        assert " boot=3 " in everything, everything
        verify = con.run("log io verify", timeout=120)
        assert re.search(r"interaction\.log lines=\d+ chain OK", verify), verify
        assert re.search(r"backup region lines=\d+ device-breaks=0 chain OK", verify), verify
        assert re.search(r"collector region lines=\d+ device-breaks=0 chain OK", verify), verify
        assert "retention_days=45" in con.run("log io config", timeout=60)
